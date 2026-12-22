//! 两个解码工作线程，缓存按条数和 RGBA 字节数双限淘汰，过期任务不写回。
use crate::{bridge, App, Msg};
use iced::widget::image::Handle;
use litepaste_core::{
    clipboard, fs_guard,
    storage::{ClipItem, Storage},
    win_hooks,
};
use std::{
    collections::{hash_map::Entry, HashMap, HashSet, VecDeque},
    os::windows::fs::MetadataExt,
    path::{Component, Path},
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
    ticket: u64,
    data: Option<(Handle, usize)>,
}

struct Job {
    key: Key,
    ticket: u64,
    item: ClipItem,
}

#[derive(Default)]
pub struct Cache {
    recent: VecDeque<Decoded>,
    pending: HashMap<Key, u64>,
    ticket: u64,
    bytes: usize,
    queue: Option<mpsc::SyncSender<Job>>,
}

pub fn supports_thumbnail(item: &ClipItem) -> bool {
    item.kind == "image"
        || (item.kind == "files"
            && item.char_count == 1
            && clipboard::is_image_file_path(&item.preview))
}

fn local_path(value: &str) -> Option<&Path> {
    let path = Path::new(value);
    (path.is_absolute()
        && !fs_guard::is_unc_like(path)
        && !path.components().any(|part| part == Component::ParentDir))
    .then_some(path)
}

// 仅在后台探测首个本地路径。没有权限或不受信任时不猜测文件已删除。
pub fn file_info(item: &ClipItem) -> (bool, Option<String>) {
    if (item.kind != "files" && item.sub_kind != "path")
        || (item.kind == "files" && matches!(item.hash_ver, 1 | 3))
    {
        return (false, None);
    }
    let Some(path) = item
        .content
        .lines()
        .next()
        .map(str::trim)
        .and_then(local_path)
    else {
        return (false, None);
    };
    match std::fs::symlink_metadata(path) {
        Ok(meta)
            if supports_thumbnail(item)
                && meta.is_file()
                && meta.file_attributes() & fs_guard::ATTR_REPARSE_POINT == 0 =>
        {
            // 文件记录的 hash 只标识路径；磁盘文件被替换后不能沿用旧图。
            let key = format!("{}:{}:{}", item.hash, meta.len(), meta.last_write_time());
            (false, Some(key))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (true, None),
        _ => (false, None),
    }
}

fn decode(storage: &Storage, job: &Job) -> Option<(Handle, usize)> {
    let key = &job.key;
    if key.generation != storage.generation() || win_hooks::is_maintenance_paused() {
        return None;
    }
    let single_file = key.thumb && job.item.kind == "files";
    if key.thumb && job.item.is_sensitive && !single_file {
        // 兼容旧标记：允许查看未加备注的记录，但不重新生成明文磁盘缓存。
        let img = storage.reveal_thumb_at_generation(&job.item, key.generation)?;
        let size = img.len();
        return Some((
            crate::privacy::private_image(img.width(), img.height(), img.into_raw()),
            size,
        ));
    }
    let path = if single_file {
        let current = storage.get_by_id(key.id).ok()??;
        if current.content != job.item.content
            || file_info(&current).1.as_ref() != Some(&key.identity)
        {
            return None;
        }
        storage.resolve_image_source_path(&current)?
    } else if key.thumb {
        storage.ensure_thumb_at_generation(&job.item, key.generation)?
    } else {
        local_path(&job.item.source_exe)?;
        storage.ensure_icon_at_generation(&job.item.source_exe, key.generation)?
    };
    local_path(path.to_str()?)?;
    let bytes = clipboard::read_image_bytes(&path).ok()?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    let (mib, side) = if single_file {
        (128, 16_384)
    } else {
        (16, 2048)
    };
    limits.max_alloc = Some(mib * 1024 * 1024);
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let rgba = if single_file && image.width().max(image.height()) > 320 {
        image.thumbnail(320, 320)
    } else {
        image
    }
    .into_rgba8();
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
                bridge::emit(Msg::Asset(Decoded {
                    key: job.key,
                    ticket: job.ticket,
                    data,
                }));
            })
            .expect("启动图片解码线程");
    }
    tx
}

impl Cache {
    fn fetch(&mut self, storage: &Storage, item: &ClipItem, key: Key) -> Option<Handle> {
        if let Some(pos) = self.recent.iter().position(|r| r.key == key) {
            let result = self.recent.remove(pos)?;
            let handle = result.data.as_ref().map(|d| d.0.clone());
            self.recent.push_front(result);
            return handle;
        }
        if let Entry::Vacant(entry) = self.pending.entry(key) {
            let queue = self.queue.get_or_insert_with(|| workers(storage));
            self.ticket = self.ticket.wrapping_add(1);
            if queue
                .try_send(Job {
                    key: entry.key().clone(),
                    ticket: self.ticket,
                    item: item.clone(),
                })
                .is_ok()
            {
                entry.insert(self.ticket);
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

    pub fn forget_noted(&mut self, items: &[ClipItem]) {
        let ids: HashSet<_> = items
            .iter()
            .filter(|i| !i.note.trim().is_empty())
            .map(|i| i.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        self.forget_thumbs(|id| ids.contains(&id));
    }

    fn forget_thumbs(&mut self, remove: impl Fn(i64) -> bool) {
        self.pending.retain(|key, _| !key.thumb || !remove(key.id));
        self.recent
            .retain(|entry| !entry.key.thumb || !remove(entry.key.id));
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
        if !self.visible
            || self.list_generation != self.storage.generation()
            || win_hooks::is_maintenance_paused()
        {
            return;
        }
        let generation = self.list_generation;
        for i in self.layout.range(self.offset, self.viewport) {
            let row = &self.layout.rows[i];
            let item = &self.history.items[i];
            if item.id != row.id {
                continue;
            }
            if let Some(identity) = row.thumb_key.as_ref().filter(|_| !row.masked) {
                let key = Key {
                    generation,
                    id: row.id,
                    thumb: true,
                    identity: identity.clone(),
                };
                if let Some(handle) = self.assets.fetch(&self.storage, item, key) {
                    self.thumbs.insert(row.id, handle);
                }
            }
            let exe = &row.source_exe_key;
            if !exe.is_empty() && !self.icons.contains_key(exe) {
                let key = Key {
                    generation,
                    id: 0,
                    thumb: false,
                    identity: exe.clone(),
                };
                if let Some(handle) = self.assets.fetch(&self.storage, item, key) {
                    self.icons.insert(exe.clone(), handle);
                }
            }
        }
    }

    pub fn accept_asset(&mut self, result: Decoded) {
        let key = &result.key;
        // 清理缓存后可能给同一张图片重新排队，旧任务不能移除新请求。
        if self.assets.pending.get(key) != Some(&result.ticket) {
            return;
        }
        self.assets.pending.remove(key);
        if !self.visible
            || self.list_generation != key.generation
            || self.storage.generation() != key.generation
            || win_hooks::is_maintenance_paused()
        {
            return;
        }
        if self.layout.rows.iter().any(|row| {
            if key.thumb {
                !row.masked && row.id == key.id && row.thumb_key.as_ref() == Some(&key.identity)
            } else {
                row.source_exe_key == key.identity
            }
        }) {
            self.assets.put(result);
        }
        self.load_assets();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{tests::sample, Layout};

    #[test]
    fn a_hundred_clips_share_one_icon_job_and_cache_entry() {
        let mut app = sample("asset-icons");
        let mut item = app
            .history
            .items
            .iter()
            .find(|i| i.kind == "text")
            .unwrap()
            .clone();
        app.history.items = (1..=100)
            .map(|id| {
                item.id = id;
                item.source_exe = if id % 2 == 0 {
                    r"C:\Apps\Editor.EXE"
                } else {
                    r"c:\apps\editor.exe"
                }
                .into();
                item.clone()
            })
            .collect();
        app.layout = Layout::new(&app.history.items, "", false);
        app.viewport = *app.layout.prefix_y.last().unwrap();
        let (tx, rx) = mpsc::sync_channel(100);
        app.assets.queue = Some(tx);
        app.load_assets();
        let job = rx.try_recv().unwrap();
        assert_eq!(job.key.id, 0);
        assert_eq!(job.key.identity, r"c:\apps\editor.exe");
        assert_eq!(app.assets.pending.len(), 1);
        assert!(rx.try_recv().is_err());
        let result = |job: Job| Decoded {
            key: job.key,
            ticket: job.ticket,
            data: Some((Handle::from_rgba(1, 1, vec![0; 4]), 4)),
        };
        app.assets.clear();
        app.load_assets();
        app.accept_asset(result(job));
        assert!(app.icons.is_empty());
        assert_eq!(app.assets.pending.len(), 1);
        app.accept_asset(result(rx.try_recv().unwrap()));
        app.load_assets();
        assert_eq!(app.icons.len(), 1);
        assert_eq!(app.assets.recent.len(), 1);
        assert_eq!(app.assets.bytes, 4);
        assert!(rx.try_recv().is_err());
        item.id = 0;
        item.note = "摘要".into();
        app.assets.forget_noted(&[item]);
        assert_eq!(app.assets.recent.len(), 1);
    }

    #[test]
    fn single_local_image_is_scaled_and_removed_source_invalidates_its_thumbnail() {
        let mut app = sample("file-thumb");
        let path = app.storage.data_dir().join("wide.PNG");
        image::RgbaImage::from_pixel(2560, 512, image::Rgba([40, 110, 220, 255]))
            .save(&path)
            .unwrap();
        let id = app
            .storage
            .upsert_files(&[path.to_string_lossy().into_owned()], "资源管理器")
            .unwrap();
        app.history.items = vec![app.storage.get_by_id(id).unwrap().unwrap()];
        let (tx, rx) = mpsc::sync_channel(4);
        app.assets.queue = Some(tx);
        app.layout = Layout::for_query(&app.history.items, "", true, true);
        assert!(app.layout.rows[0].image_height > 0.);
        app.load_assets();
        let job = rx.try_recv().unwrap();
        let data = decode(&app.storage, &job);
        assert!(matches!(
            &data,
            Some((
                Handle::Rgba {
                    width: 320,
                    height: 64,
                    ..
                },
                _
            ))
        ));
        app.accept_asset(Decoded {
            key: job.key,
            ticket: job.ticket,
            data,
        });
        assert!(app.thumbs.contains_key(&id));
        std::fs::remove_file(path).unwrap();
        app.layout = Layout::for_query(&app.history.items, "", true, true);
        app.load_assets();
        assert!(app.layout.rows[0].file_missing);
        assert!(app.thumbs.is_empty() && rx.try_recv().is_err());
        let item = &mut app.history.items[0];
        item.kind = "text".into();
        item.sub_kind = "path".into();
        assert!(file_info(item).0);
        item.kind = "files".into();
        for path in [
            r"\\server.invalid\share\wide.PNG",
            r"..\wide.PNG",
            r"C:\A\..\wide.PNG",
        ] {
            item.content = path.into();
            assert_eq!(file_info(item), (false, None));
        }
        for ext in ["png", "JPG", "jpeg", "webp", "bmp", "gif"] {
            item.preview = format!("test.{ext}");
            assert!(supports_thumbnail(item));
        }
        item.char_count = 2;
        assert!(!supports_thumbnail(item));
        item.char_count = 1;
        item.is_sensitive = true;
        assert!(supports_thumbnail(item));
    }

    #[test]
    fn old_sensitive_image_without_a_note_is_visible_without_disk_cache() {
        let mut app = sample("legacy-thumbnail");
        let id = app
            .history
            .items
            .iter()
            .find(|i| i.kind == "image")
            .unwrap()
            .id;
        app.storage.set_item_sensitive(id, true).unwrap();
        let item = app.storage.get_by_id(id).unwrap().unwrap();
        assert!(item.thumb_path.is_empty());
        let (tx, rx) = mpsc::sync_channel(4);
        app.assets.queue = Some(tx);
        app.history.items = vec![item];
        app.layout = Layout::for_query(&app.history.items, "", false, true);
        app.load_assets();
        let job = rx.try_recv().unwrap();
        let data = decode(&app.storage, &job);
        assert!(data.is_some());
        app.accept_asset(Decoded {
            key: job.key,
            ticket: job.ticket,
            data,
        });
        assert!(app.thumbs.contains_key(&id));
        assert!(app
            .storage
            .get_by_id(id)
            .unwrap()
            .unwrap()
            .thumb_path
            .is_empty());
        app.history.items[0].note = "only note".into();
        app.assets.forget_noted(&app.history.items);
        app.layout = Layout::for_query(&app.history.items, "", false, true);
        app.load_assets();
        assert!(app.thumbs.is_empty() && app.assets.recent.is_empty() && rx.try_recv().is_err());
    }

    #[test]
    fn eviction_enforces_count_and_bytes() {
        let mut cache = Cache::default();
        for id in 0..120 {
            cache.put(Decoded {
                ticket: 0,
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
                ticket: 0,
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
