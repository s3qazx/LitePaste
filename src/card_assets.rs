use super::*;
use std::collections::VecDeque;
use std::sync::atomic::AtomicU64;

pub(super) struct ImageLru<K> {
    entries: VecDeque<(K, Option<Image>, usize)>,
    bytes: usize,
    limit: usize,
    budget: usize,
}

impl<K: Eq> ImageLru<K> {
    fn new(limit: usize, budget: usize) -> Self {
        Self { entries: VecDeque::new(), bytes: 0, limit, budget }
    }

    pub(super) fn get(&mut self, key: &K) -> Option<Option<Image>> {
        let at = self.entries.iter().position(|e| &e.0 == key)?;
        let entry = self.entries.remove(at)?;
        let value = entry.1.clone();
        self.entries.push_back(entry);
        Some(value)
    }

    pub(super) fn contains_key(&self, key: &K) -> bool {
        self.entries.iter().any(|e| &e.0 == key)
    }

    fn remove(&mut self, key: &K) {
        if let Some(at) = self.entries.iter().position(|e| &e.0 == key) {
            self.bytes -= self.entries.remove(at).unwrap().2;
        }
    }

    fn trim(&mut self, count: usize) {
        while self.entries.len() > count || self.bytes > self.budget {
            self.bytes -= self.entries.pop_front().unwrap().2;
        }
    }

    fn insert(&mut self, key: K, image: Option<Image>) {
        self.remove(&key);
        let bytes = image.as_ref().map_or(0, |img| {
            let size = img.size();
            size.width as usize * size.height as usize * 4
        });
        if bytes > self.budget { return; }
        self.entries.push_back((key, image, bytes));
        self.bytes += bytes;
        self.trim(self.limit);
    }
}

const ICON_MISS_TTL: std::time::Duration = std::time::Duration::from_secs(30);

thread_local! {
    pub(super) static APP_ICON_CACHE: RefCell<ImageLru<String>> = RefCell::new(ImageLru::new(96, 512*1024));
    static ICON_MISS_AT: RefCell<std::collections::HashMap<String, std::time::Instant>> =
        RefCell::new(std::collections::HashMap::new());
    // 16 张满尺寸 360x360 RGBA 缩略图约 7.91 MiB，与隐藏时 trim(16) 对齐
    pub(super) static THUMB_CACHE: RefCell<ImageLru<i64>> = RefCell::new(ImageLru::new(64, 8*1024*1024));
}

type Job = (u64, i64);
struct ThumbJob {
    generation: u64,
    id: i64,
    need_thumb: bool,
    need_icon: bool,
}
static THUMB_WORKER: OnceLock<mpsc::SyncSender<ThumbJob>> = OnceLock::new();
static PROBE_WORKER: OnceLock<mpsc::SyncSender<Job>> = OnceLock::new();
pub(super) static THUMB_PENDING: Mutex<Option<HashSet<Job>>> = Mutex::new(None);
static PROBE_PENDING: Mutex<Option<HashSet<Job>>> = Mutex::new(None);
type IconPendingMap = std::collections::HashMap<(u64, String), Vec<i64>>;
static ICON_PENDING: Mutex<Option<IconPendingMap>> = Mutex::new(None);
static PREVIEW_REQUEST: AtomicU64 = AtomicU64::new(0);

fn icon_miss_fresh(exe: &str, now: std::time::Instant) -> bool {
    ICON_MISS_AT.with(|map| {
        let mut map = map.borrow_mut();
        match map.get(exe).copied() {
            Some(at) if now.saturating_duration_since(at) < ICON_MISS_TTL => true,
            Some(_) => {
                map.remove(exe);
                false
            }
            None => false,
        }
    })
}

fn record_icon_miss(exe: String, now: std::time::Instant) {
    ICON_MISS_AT.with(|map| {
        let mut map = map.borrow_mut();
        if map.len() >= 96 {
            map.retain(|_, at| now.saturating_duration_since(*at) < ICON_MISS_TTL);
            if map.len() >= 96 {
                if let Some(oldest) = map.iter().min_by_key(|(_, at)| **at).map(|(k, _)| k.clone()) {
                    map.remove(&oldest);
                }
            }
        }
        map.insert(exe, now);
    });
}

fn claim_icon_fetch(generation: u64, exe: &str, clip_id: i64) -> bool {
    let mut guard = ICON_PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(std::collections::HashMap::new);
    map.retain(|(gen, _), _| *gen == generation);
    let key = (generation, exe.to_string());
    if let Some(waiters) = map.get_mut(&key) {
        if !waiters.contains(&clip_id) && waiters.len() < 256 {
            waiters.push(clip_id);
        }
        false
    } else {
        map.insert(key, vec![clip_id]);
        true
    }
}

fn take_icon_waiters(generation: u64, exe: &str) -> Vec<i64> {
    let mut guard = ICON_PENDING.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_mut()
        .and_then(|map| map.remove(&(generation, exe.to_string())))
        .unwrap_or_default()
}

fn claim_probe_job(generation: u64, id: i64) -> bool {
    let mut guard = PROBE_PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let set = guard.get_or_insert_with(HashSet::new);
    set.retain(|&(gen, _)| gen == generation);
    set.insert((generation, id))
}

fn finish_probe_job(generation: u64, id: i64) {
    if let Some(set) = PROBE_PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        set.remove(&(generation, id));
    }
}

pub(super) fn queue_thumbnail(item: &ClipItem) {
    let Some(sender) = THUMB_WORKER.get() else { return };
    let generation = UI_MODEL_GENERATION.with(|g| g.get());
    let need_thumb = can_show_thumbnail(item)
        && (item.is_sensitive || !THUMB_CACHE.with(|c| c.borrow().contains_key(&item.id)));
    let now = std::time::Instant::now();
    let icon_cached = item.source_exe.is_empty()
        || APP_ICON_CACHE.with(|c| c.borrow().contains_key(&item.source_exe))
        || icon_miss_fresh(&item.source_exe, now);
    let need_icon = if !icon_cached {
        claim_icon_fetch(generation, &item.source_exe, item.id)
    } else {
        false
    };
    if !need_thumb && !need_icon {
        return;
    }
    let key = (generation, item.id);
    let mut pending = THUMB_PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let pending = pending.get_or_insert_with(HashSet::new);
    pending.retain(|&(gen, _)| gen == generation);
    if pending.insert(key) {
        let job = ThumbJob {
            generation,
            id: item.id,
            need_thumb,
            need_icon,
        };
        if sender.try_send(job).is_err() {
            pending.remove(&key);
            if need_icon {
                let _ = take_icon_waiters(generation, &item.source_exe);
            }
        }
    } else if need_icon {
        let _ = take_icon_waiters(generation, &item.source_exe);
    }
}

pub(super) fn queue_probe(id: i64) {
    let Some(tx) = PROBE_WORKER.get() else { return };
    let generation = UI_MODEL_GENERATION.with(|g| g.get());
    if claim_probe_job(generation, id) && tx.try_send((generation, id)).is_err() {
        finish_probe_job(generation, id);
    }
}

fn decode(path: &Path, max_side: u32) -> Option<image::RgbaImage> {
    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    Some(if img.width().max(img.height()) > max_side {
        img.thumbnail(max_side, max_side).into_rgba8()
    } else { img.into_rgba8() })
}

fn ui_image(pixels: image::RgbaImage) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        pixels.as_raw(), pixels.width(), pixels.height()))
}

pub(super) fn update_card(win: &AppWindow, id: i64, update: impl FnOnce(&mut ClipCardData)) {
    let model = win.get_items();
    for index in 0..model.row_count() {
        if let Some(mut row) = model.row_data(index) {
            if row.id as i64 == id {
                update(&mut row);
                model.set_row_data(index, row);
                break;
            }
        }
    }
}

fn probe(item: &ClipItem) -> (bool, &'static str) {
    if item.kind == "files" {
        let (missing, reveal) = file_status(&item.content);
        (missing, if reveal { "reveal_file" } else { "" })
    } else { (false, compute_ext_action(item)) }
}

fn thumbnail(storage: &Storage, item: &ClipItem, generation: u64) -> Option<image::RgbaImage> {
    if !can_show_thumbnail(item) { return None; }
    storage.ensure_thumb_at_generation(item, generation).and_then(|p| decode(&p, 360))
}

fn preview_pixels(st: &Storage, item: &ClipItem) -> Option<image::RgbaImage> {
    st.resolve_image_source_path(item).and_then(|p| decode(&p, 2048))
}

fn apply_preview(win: &AppWindow, pixels: image::RgbaImage) {
    win.set_preview_image(ui_image(pixels));
    win.set_preview_has_image(true);
}

fn apply_probe(row: &mut ClipCardData, (missing, action): (bool, &str)) {
    row.file_missing = missing;
    row.ext_action = action.into();
    if missing { row.has_thumb = false; row.thumb = Image::default(); remove_thumb_cache(row.id as i64); }
}

#[cfg(test)]
fn apply_thumb(row: &mut ClipCardData, pixels: Option<image::RgbaImage>) {
    if let Some(img) = pixels.filter(|_| !row.file_missing).map(ui_image) {
        if !row.is_sensitive { THUMB_CACHE.with(|c| c.borrow_mut().insert(row.id as i64, Some(img.clone()))); }
        row.thumb = img;
        row.has_thumb = true;
    }
}

// 同步等待后台结果，供无事件循环的单测和确定性布局截图使用。
#[cfg(test)]
pub(super) fn resolved_card(st: &Storage, item: &ClipItem) -> ClipCardData {
    let mut row = to_card_data(item, "", &st.data_dir());
    let (status, thumb) = std::thread::scope(|scope|
        scope.spawn(|| (probe(item), thumbnail(st, item, st.generation()))).join().unwrap());
    apply_probe(&mut row, status);
    apply_thumb(&mut row, thumb);
    row
}

#[cfg(test)]
pub(super) fn resolve_preview(win: &AppWindow, st: &Storage, item: &ClipItem) {
    let pixels = std::thread::scope(|scope| scope.spawn(|| preview_pixels(st, item)).join().unwrap());
    apply_preview(win, pixels.unwrap());
}

pub(super) fn start_thumbnail_worker(storage: Storage, weak: slint::Weak<AppWindow>, visible: Arc<AtomicBool>) {
    let (tx, rx) = mpsc::sync_channel::<Job>(256);
    PROBE_WORKER.set(tx).expect("重复启动文件探测");
    let (st, ui, vis) = (storage.clone(), weak.clone(), visible.clone());
    std::thread::Builder::new().name("litepaste-probe".into()).spawn(move || {
        while let Ok((generation, id)) = rx.recv() {
            if generation != st.generation() || !vis.load(Ordering::Relaxed) {
                finish_probe_job(generation, id);
                continue;
            }
            let Ok(Some(item)) = st.get_by_id(id) else {
                finish_probe_job(generation, id);
                continue;
            };
            let status = probe(&item);
            if !vis.load(Ordering::Relaxed) || generation != st.generation() {
                finish_probe_job(generation, id);
                continue;
            }
            let (st, ui, vis) = (st.clone(), ui.clone(), vis.clone());
            let sent = slint::invoke_from_event_loop(move || {
                finish_probe_job(generation, id);
                if generation != st.generation() || !ui_item_ops_ready(&st) || !vis.load(Ordering::Relaxed) { return; }
                if let Some(win) = ui.upgrade() {
                    update_card(&win, id, |row| apply_probe(row, status));
                }
            });
            if sent.is_err() {
                finish_probe_job(generation, id);
            }
        }
    }).expect("启动文件探测失败");

    let (tx, rx) = mpsc::sync_channel::<ThumbJob>(256);
    THUMB_WORKER.set(tx).expect("重复启动缩略图线程");
    std::thread::Builder::new().name("litepaste-thumb".into()).spawn(move || {
        while let Ok(job) = rx.recv() {
            let ThumbJob { generation, id, need_thumb, need_icon } = job;
            let finish_thumb = move || {
                if let Some(pending) = THUMB_PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    pending.remove(&(generation, id));
                }
            };
            if generation != storage.generation() || !visible.load(Ordering::Relaxed) {
                finish_thumb();
                continue;
            }
            let Ok(Some(item)) = storage.get_by_id(id) else {
                finish_thumb();
                continue;
            };
            let exe = item.source_exe.clone();
            let is_sensitive = item.is_sensitive;
            let thumb = if need_thumb { thumbnail(&storage, &item, generation) } else { None };
            let icon = if need_icon && !exe.is_empty() {
                storage.ensure_icon_at_generation(&exe, generation).and_then(|p| decode(&p, 64))
            } else {
                None
            };
            if !visible.load(Ordering::Relaxed) || generation != storage.generation() {
                if need_icon && !exe.is_empty() {
                    let _ = take_icon_waiters(generation, &exe);
                }
                finish_thumb();
                continue;
            }
            let (st, ui, vis) = (storage.clone(), weak.clone(), visible.clone());
            let sent_exe = exe.clone();
            let sent = slint::invoke_from_event_loop(move || {
                finish_thumb();
                let waiters = if need_icon && !sent_exe.is_empty() {
                    take_icon_waiters(generation, &sent_exe)
                } else {
                    Vec::new()
                };
                if generation != st.generation() || !ui_item_ops_ready(&st) { return; }
                let icon_img = icon.map(ui_image);
                if need_icon && !sent_exe.is_empty() {
                    if let Some(ref img) = icon_img {
                        ICON_MISS_AT.with(|m| { m.borrow_mut().remove(&sent_exe); });
                        APP_ICON_CACHE.with(|c| c.borrow_mut().insert(sent_exe.clone(), Some(img.clone())));
                    } else {
                        record_icon_miss(sent_exe.clone(), std::time::Instant::now());
                    }
                }
                let thumb_img = thumb.map(ui_image);
                if let Some(ref img) = thumb_img {
                    if !is_sensitive {
                        THUMB_CACHE.with(|c| c.borrow_mut().insert(id, Some(img.clone())));
                    }
                }
                if !vis.load(Ordering::Relaxed) { return; }
                if let Some(win) = ui.upgrade() {
                    if let Some(ref img) = icon_img {
                        for waiter_id in waiters {
                            update_card(&win, waiter_id, |row| {
                                row.app_icon = img.clone();
                                row.has_app_icon = true;
                            });
                        }
                    }
                    if let Some(img) = thumb_img {
                        update_card(&win, id, |row| {
                            if row.is_sensitive {
                                remove_thumb_cache(id);
                            }
                            if !row.file_missing {
                                row.thumb = img;
                                row.has_thumb = true;
                            } else {
                                remove_thumb_cache(id);
                            }
                        });
                    }
                }
            });
            if sent.is_err() {
                if need_icon && !exe.is_empty() {
                    let _ = take_icon_waiters(generation, &exe);
                }
                finish_thumb();
            }
        }
    }).expect("启动缩略图后台线程失败");
}

struct PreviewJob {
    ui: slint::Weak<AppWindow>,
    st: Storage,
    generation: u64,
    id: i64,
    request: u64,
}

// 最多一项执行、一项待处理。连续切换详情只需解码最后一张。
static NEXT_PREVIEW: Mutex<Option<PreviewJob>> = Mutex::new(None);

pub(super) fn queue_preview(win: &AppWindow, st: &Storage, id: i64) {
    static WAKE: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
    let wake = WAKE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new().name("litepaste-preview".into()).spawn(move || {
            while rx.recv().is_ok() {
                let job = NEXT_PREVIEW.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(job) = job { decode_preview(job); }
            }
        }).expect("启动预览线程失败");
        tx
    });
    let job = PreviewJob { ui: win.as_weak(), st: st.clone(), generation: st.generation(), id,
        request: PREVIEW_REQUEST.fetch_add(1, Ordering::Relaxed) + 1 };
    *NEXT_PREVIEW.lock().unwrap_or_else(|e| e.into_inner()) = Some(job);
    let _ = wake.try_send(());
}

fn decode_preview(job: PreviewJob) {
    let PreviewJob { ui, st, generation, id, request } = job;
    if request != PREVIEW_REQUEST.load(Ordering::Relaxed) || generation != st.generation() { return; }
    let Ok(Some(item)) = st.get_by_id(id) else { return };
    let Some(pixels) = preview_pixels(&st, &item) else { return };
    if request != PREVIEW_REQUEST.load(Ordering::Relaxed) { return; }
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(win) = ui.upgrade() {
            if request == PREVIEW_REQUEST.load(Ordering::Relaxed) && generation == st.generation()
                && ui_item_ops_ready(&st) && win.get_preview_open() && win.get_preview_id() as i64 == id {
                apply_preview(&win, pixels);
            }
        }
    });
}

pub(super) fn clear_thumb_cache() {
    APP_ICON_CACHE.with(|c| c.borrow_mut().trim(0));
    ICON_MISS_AT.with(|m| m.borrow_mut().clear());
    THUMB_CACHE.with(|c| c.borrow_mut().trim(0));
    if let Some(set) = PROBE_PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        set.clear();
    }
    if let Some(map) = ICON_PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        map.clear();
    }
}

pub(super) fn remove_thumb_cache(id: i64) {
    THUMB_CACHE.with(|c| c.borrow_mut().remove(&id));
}

pub(super) fn release_hidden_cards(win: &AppWindow) {
    PREVIEW_REQUEST.fetch_add(1, Ordering::Relaxed);
    NEXT_PREVIEW.lock().unwrap_or_else(|e| e.into_inner()).take();
    THUMB_CACHE.with(|c| c.borrow_mut().trim(16));
    APP_ICON_CACHE.with(|c| c.borrow_mut().trim(32));
    ICON_MISS_AT.with(|m| {
        let now = std::time::Instant::now();
        m.borrow_mut().retain(|_, at| now.saturating_duration_since(*at) < ICON_MISS_TTL);
    });
    win.set_context_open(false);
    // 模型行也持有 Image 引用。下次显示总会重新查询，隐藏时统一释放。
    win.set_items(ModelRc::default());
    if win.get_loaded_limit() > 80 { win.set_loaded_limit(80); }
    reset_geometry(win, u64::MAX);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sensitive_pixels_never_enter_the_hot_cache() {
        let mut row = ClipCardData { is_sensitive: true, id: 7, ..Default::default() };
        apply_thumb(&mut row, Some(image::RgbaImage::new(8,8)));
        assert!(row.has_thumb);
        THUMB_CACHE.with(|c| assert!(!c.borrow().contains_key(&7)));
    }

    #[test]
    fn lru_enforces_both_limits_and_recency() {
        let mut cache = ImageLru::new(3, 32);
        let img = || Some(Image::from_rgba8(SharedPixelBuffer::new(2,2)));
        cache.insert(1, img()); cache.insert(2, img());
        cache.get(&1); cache.insert(3, img());
        assert!(!cache.contains_key(&2) && cache.contains_key(&1));
        cache.insert(4, None); cache.insert(5, None);
        assert_eq!(cache.entries.len(), 3);
        assert!(!cache.contains_key(&1));
        cache.trim(0);
        assert_eq!(cache.bytes, 0);
    }

    #[test]
    fn probe_and_icon_pending_dedup_and_prune_old_generations() {
        assert!(claim_probe_job(1, 10));
        assert!(!claim_probe_job(1, 10));
        assert!(claim_probe_job(2, 10));
        finish_probe_job(2, 10);
        assert!(claim_probe_job(2, 10));
        finish_probe_job(2, 10);

        assert!(claim_icon_fetch(2, "chrome.exe", 1));
        assert!(!claim_icon_fetch(2, "chrome.exe", 2));
        assert!(!claim_icon_fetch(2, "chrome.exe", 2));
        assert_eq!(take_icon_waiters(2, "chrome.exe"), vec![1, 2]);
        assert!(take_icon_waiters(2, "chrome.exe").is_empty());
    }

    #[test]
    fn icon_miss_cooldown_expires_and_allows_retry() {
        let now = std::time::Instant::now();
        record_icon_miss("tmp-missing.exe".into(), now);
        assert!(icon_miss_fresh("tmp-missing.exe", now + std::time::Duration::from_secs(5)));
        assert!(!icon_miss_fresh("tmp-missing.exe", now + ICON_MISS_TTL));
    }

    #[test]
    fn thumb_budget_fits_sixteen_square_360_images() {
        let mut cache = ImageLru::new(64, 8 * 1024 * 1024);
        for id in 0..16 {
            let img = Image::from_rgba8(SharedPixelBuffer::new(360, 360));
            cache.insert(id, Some(img));
        }
        assert_eq!(cache.entries.len(), 16);
    }
}
