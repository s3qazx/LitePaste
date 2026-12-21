//! 两个解码工作线程，缓存按条数和 RGBA 字节数双限淘汰，过期任务不写回。
use crate::{bridge, App, Msg};
use iced::widget::image::Handle;
use litepaste_core::{
    clipboard,
    storage::{ClipItem, Storage},
};
use std::{
    collections::{HashSet, VecDeque},
    sync::{mpsc, Arc, Mutex},
};

const MAX_ENTRIES: usize = 96;
const MAX_BYTES: usize = 12 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Key {
    generation: u64,
    id: i64,
    thumb: bool,
    identity: String,
}

#[derive(Clone)]
pub struct Decoded {
    key: Key,
    data: Option<(Handle, usize)>,
}

struct Job {
    key: Key,
    item: ClipItem,
}

#[derive(Default)]
pub struct Cache {
    recent: VecDeque<Decoded>,
    pending: HashSet<Key>,
    bytes: usize,
    queue: Option<mpsc::SyncSender<Job>>,
}

fn decode(storage: &Storage, job: &Job) -> Option<(Handle, usize)> {
    let key = &job.key;
    if key.generation != storage.generation() || job.item.is_sensitive {
        return None;
    }
    let path = if key.thumb {
        storage.ensure_thumb_at_generation(&job.item, key.generation)?
    } else {
        storage.ensure_icon_at_generation(&job.item.source_exe, key.generation)?
    };
    let bytes = clipboard::read_image_bytes(&path).ok()?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(16 * 1024 * 1024);
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.into_rgba8();
    let size = rgba.len();
    Some((
        Handle::from_rgba(rgba.width(), rgba.height(), rgba.into_raw()),
        size,
    ))
}

fn workers(storage: &Storage) -> mpsc::SyncSender<Job> {
    let (tx, rx) = mpsc::sync_channel::<Job>(48);
    let rx = Arc::new(Mutex::new(rx));
    for n in 0..2 {
        let rx = rx.clone();
        let storage = storage.clone();
        std::thread::Builder::new()
            .name(format!("litepaste-assets-{n}"))
            .spawn(move || loop {
                let Ok(job) = rx.lock().unwrap().recv() else {
                    break;
                };
                let data = decode(&storage, &job);
                bridge::emit(Msg::Asset(Decoded { key: job.key, data }));
            })
            .expect("启动图片解码线程");
    }
    tx
}

impl Cache {
    fn fetch(&mut self, storage: &Storage, item: &ClipItem, thumb: bool) -> Option<Handle> {
        if item.is_sensitive
            || (thumb && item.kind != "image")
            || (!thumb && item.source_exe.is_empty())
        {
            return None;
        }
        let key = Key {
            generation: storage.generation(),
            id: item.id,
            thumb,
            identity: if thumb {
                item.hash.clone()
            } else {
                item.source_exe.clone()
            },
        };
        if let Some(pos) = self.recent.iter().position(|r| r.key == key) {
            let result = self.recent.remove(pos)?;
            let handle = result.data.as_ref().map(|d| d.0.clone());
            self.recent.push_front(result);
            return handle;
        }
        if !self.pending.contains(&key) {
            let queue = self.queue.get_or_insert_with(|| workers(storage));
            if queue
                .try_send(Job {
                    key: key.clone(),
                    item: item.clone(),
                })
                .is_ok()
            {
                self.pending.insert(key);
            }
        }
        None
    }

    fn put(&mut self, result: Decoded) {
        self.bytes += result.data.as_ref().map_or(0, |d| d.1);
        self.recent.push_front(result);
        while self.bytes > MAX_BYTES || self.recent.len() > MAX_ENTRIES {
            let Some(removed) = self.recent.pop_back() else {
                break;
            };
            self.bytes -= removed.data.map_or(0, |d| d.1);
        }
    }

    pub fn forget_sensitive(&mut self, items: &[ClipItem]) {
        let ids: HashSet<_> = items
            .iter()
            .filter(|i| i.is_sensitive)
            .map(|i| i.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        self.pending.retain(|key| !ids.contains(&key.id));
        self.recent.retain(|entry| !ids.contains(&entry.key.id));
        self.bytes = self
            .recent
            .iter()
            .filter_map(|e| e.data.as_ref())
            .map(|(_, n)| *n)
            .sum();
    }

    pub fn clear(&mut self) {
        self.pending.clear();
        self.recent.clear();
        self.bytes = 0;
    }
}

impl App {
    pub fn load_assets(&mut self) {
        self.thumbs.clear();
        self.icons.clear();
        if !self.visible || self.list_generation != self.storage.generation() {
            return;
        }
        for item in &self.history.items[self.layout.range(self.offset, self.viewport)] {
            if let Some(handle) = self.assets.fetch(&self.storage, item, true) {
                self.thumbs.insert(item.id, handle);
            }
            if let Some(handle) = self.assets.fetch(&self.storage, item, false) {
                self.icons.insert(item.id, handle);
            }
        }
    }

    pub fn accept_asset(&mut self, result: Decoded) {
        let key = &result.key;
        if !self.assets.pending.remove(key)
            || !self.visible
            || self.storage.generation() != key.generation
        {
            return;
        }
        if self
            .history
            .items
            .iter()
            .any(|i| i.id == key.id && !i.is_sensitive)
        {
            self.assets.put(result);
            self.load_assets();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn eviction_enforces_count_and_bytes() {
        let mut cache = Cache::default();
        for id in 0..120 {
            cache.put(Decoded {
                key: Key {
                    generation: 0,
                    id,
                    thumb: true,
                    identity: String::new(),
                },
                data: None,
            });
        }
        assert_eq!(cache.recent.len(), MAX_ENTRIES);
        for id in 120..124 {
            let handle = Handle::from_rgba(1, 1, vec![0; 4]);
            cache.put(Decoded {
                key: Key {
                    generation: 1,
                    id,
                    thumb: true,
                    identity: String::new(),
                },
                data: Some((handle, MAX_BYTES / 2)),
            });
        }
        assert_eq!(cache.recent.len(), 2);
        assert_eq!(cache.bytes, MAX_BYTES);
        cache.clear();
        assert!(cache.recent.is_empty());
    }
}
