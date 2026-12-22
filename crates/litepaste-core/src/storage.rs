use chrono::{Local, NaiveDateTime, TimeZone};
use directories::ProjectDirs;
use image::{imageops::FilterType, ImageBuffer, Rgba};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use rusqlite::functions::FunctionFlags;
use sha2::{Digest, Sha256};
use std::fs;
use std::collections::{BTreeMap,HashMap};
use crate::ocr::win_native::{is_cjk_script, normalize_cjk_ocr_spaces};
use crate::clipboard::{self,ClipboardSnapshot,SourceTrust};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
pub use crate::content::detect_text_sub_kind;

mod relay;
mod relay_repair;
use relay::compute_visual_signature;

/// EcoPaste 导入结果统计
#[derive(Debug, Clone)]
pub struct ImportReport {
    pub imported: usize,
    pub skipped: usize,
    pub total_scanned: usize,
}

/// 持久化应用设置（完整对齐 EcoPaste 核心配置体系，存于 SQLite settings 表）
#[derive(Debug, Clone)]
pub struct AppSettings {
    pub theme_mode: String,         // system / dark / light
    pub prefs_tab_last: String,
    pub window_position: String,    // "remember" | "follow" | "center"
    pub last_x: i32,
    pub last_y: i32,
    pub win_width: i32,             // 用户调整后的宽度，单位 DIP
    pub win_height: i32,            // 用户调整后的高度，单位 DIP
    pub confirm_delete: bool,
    pub blur_auto_hide: bool,
    pub show_taskbar_icon: bool,
    pub default_focus_search: bool,
    pub auto_clear_search: bool,
    pub back_top_on_show: bool,
    pub show_all_on_show: bool,
    pub auto_paste: String,         // "double" | "single" | "off"
    pub enable_ocr: bool,
    pub ocr_backend: String,        // "local_onnx" | "win_native" | "openai_vision"
    pub ocr_model_dir: String,      // 自定义本地 ONNX 模型文件夹（留空使用随包默认）
    pub ocr_rapidocr_exe: String,   // 可选外部 RapidOCR-json.exe 路径
    pub ocr_vision_url: String,     // OpenAI 兼容 Vision 接口地址
    pub ocr_vision_model: String,   // Vision 模型名称
    pub ocr_vision_prompt: String,  // 自定义识别 Prompt（留空使用内置）
    pub ocr_vision_auto: bool,      // Vision 模式下是否对新截图自动后台识别
    pub auto_sort_on_paste: bool,
    pub sort_mode: String,
    pub wake_hotkey: String,
    pub settings_hotkey: String,
    pub pause_hotkey: String,
    pub panel_shortcuts: crate::shortcuts::PanelShortcuts,
    pub copy_sound: bool,
    pub run_as_admin: bool,
    pub auto_check_update: bool,
    pub secret_policy: String,
    pub excluded_apps: String,
    pub auto_favorite_on_note: bool,
    pub max_history: i32,           // 0 表示不限
    pub retention_days: i32,        // 0 表示永久
    /// EcoPaste 交互：false=单击选中、双击粘贴（经典）；true=单击即粘贴
    pub single_click_paste: bool,
    pub shortcut_badges: String,   // "hide" | "hold_ctrl" | "always"
    pub mask_with_note: bool,
    pub prevent_capture: bool,
    /// 卡片密度："comfortable" | "compact"
    pub card_density: String,
    /// 窗口背景材质："mica" | "acrylic" | "solid"
    pub window_backdrop: String,
    pub renderer_backend: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme_mode: "system".to_string(),
            prefs_tab_last: "general".into(),
            window_position: "remember".to_string(),
            last_x: i32::MIN,
            last_y: i32::MIN,
            win_width: 380,
            win_height: 600,
            confirm_delete: false,
            blur_auto_hide: true,
            show_taskbar_icon: false,
            default_focus_search: false,
            auto_clear_search: false,
            back_top_on_show: false,
            show_all_on_show: false,
            auto_paste: "double".to_string(),
            enable_ocr: true,
            ocr_backend: "local_onnx".to_string(),
            ocr_model_dir: String::new(),
            ocr_rapidocr_exe: String::new(),
            ocr_vision_url: "http://127.0.0.1:11434/v1/chat/completions".to_string(),
            ocr_vision_model: String::new(),
            ocr_vision_prompt: String::new(),
            ocr_vision_auto: false,
            auto_sort_on_paste: false,
            sort_mode: "updated".into(),
            wake_hotkey: "Win+V".into(),
            settings_hotkey: "Alt+X".into(),
            pause_hotkey: String::new(),
            panel_shortcuts: crate::shortcuts::PanelShortcuts::default(),
            copy_sound: false,
            run_as_admin: false,
            auto_check_update: false,
            secret_policy: "off".into(),
            excluded_apps: String::new(),
            auto_favorite_on_note: false,
            max_history: 0,
            retention_days: 0,
            single_click_paste: false,
            shortcut_badges: "hide".into(),
            mask_with_note: true,
            prevent_capture: false,
            card_density: "comfortable".into(),
            window_backdrop: "mica".into(),
            renderer_backend: "tiny-skia".into(),
        }
    }
}

/// 剪贴板记录数据结构
#[derive(Debug, Clone)]
pub struct ClipItem {
    pub hash:String,
    pub id: i64,
    pub kind: String,       // "text" | "image" | "files"
    pub content: String,    // 文本正文 / 文件路径列表 / 图片路径
    pub preview: String,    // 卡片预览文本
    pub sub_kind: String,
    pub note: String,
    pub source_exe: String,
    pub match_source: String,
    pub ocr_text: String,   // 图片离线 OCR 识别文本
    pub image_path: String, // 原图路径
    pub thumb_path: String, // 缩略图路径
    pub width: i32,
    pub height: i32,
    pub char_count: i32,
    pub source_app: String,
    pub pinned: bool,
    pub top_pinned: bool,
    pub group_id: i64,
    pub group_name: String,
    pub use_count: i64,
    pub rich_flags: i64,
    pub is_sensitive: bool,
    pub hash_ver: i64,
    pub updated_at: i64,
}

// SQLite 成功前只托管本次新建的文件，复用的旧文件不参与回滚。
struct StagedImageFilesGuard {
    data_dir: PathBuf,
    db_instance_id: String,
    stage_names: Vec<String>,
    files: Vec<(PathBuf, u64, [u8; 32])>,
    committed: bool,
}

impl StagedImageFilesGuard {
    fn stage(
        &mut self, name: &str, bytes: &[u8], equivalent: impl FnOnce(&Path) -> bool,
    ) -> Result<PathBuf, String> {
        let hash = Sha256::digest(bytes).into();
        let (path, stage_name) = crate::backup::write_bytes_atomic_non_reparse(
            &self.data_dir, &self.db_instance_id, name, bytes, &hash, equivalent,
        )?;
        if let Some(stage_name) = stage_name {
            self.stage_names.push(stage_name);
            self.files.push((path.clone(), bytes.len() as u64, hash));
        }
        Ok(path)
    }

    fn commit(&mut self) {
        self.committed = true;
        let names: Vec<_> = self.files.iter()
            .filter_map(|(path, _, _)| path.file_name()?.to_str())
            .chain(self.stage_names.iter().map(String::as_str)).collect();
        let _ = crate::backup::remove_pending_orphan_asset_entries(&self.data_dir, &self.db_instance_id, &names);
    }
    fn rollback_entries(&mut self, file_from: usize, stage_from: usize) {
        let mut cleaned: Vec<String> = self.stage_names.drain(stage_from..).collect();
        let removed: Vec<_> = self.files.drain(file_from..).collect();
        for (path, len, hash) in removed.into_iter().rev() {
            if matches!(crate::fs_guard::remove_verified_file_atomic(&path, len, &hash),
                crate::fs_guard::RemoveFileOutcome::TransientBusy)
            {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                cleaned.push(name.to_owned());
            }
        }
        let refs: Vec<&str> = cleaned.iter().map(String::as_str).collect();
        let _ = crate::backup::remove_pending_orphan_asset_entries(&self.data_dir, &self.db_instance_id, &refs);
    }

    fn rollback_since(&mut self, file_from: usize, stage_from: usize) {
        if self.files.len() > file_from || self.stage_names.len() > stage_from {
            self.rollback_entries(file_from, stage_from);
        }
    }
}

impl Drop for StagedImageFilesGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        self.rollback_entries(0, 0);
    }
}

use crate::runtime_state::PauseState;

#[derive(Clone)]
pub struct StoragePaths {
    pub bootstrap: PathBuf,
    pub config_dir: Option<PathBuf>,
}

/// 本地 SQLite + 图片磁盘缓存存储层
#[derive(Clone)]
pub struct Storage {
    warning: Option<String>,
    degraded: Arc<std::sync::atomic::AtomicBool>,
    pub paths: StoragePaths,
    pause: Arc<PauseState>,
    pub policy_untrusted: Arc<std::sync::atomic::AtomicBool>,
    pub conn: Arc<Mutex<Connection>>,
    pub root: Arc<RwLock<PathBuf>>,
    pub file_gate: Arc<Mutex<()>>,
    phase_b_wake:Arc<Mutex<Option<std::sync::mpsc::SyncSender<()>>>>,
    pub generation: Arc<AtomicU64>,
}

#[derive(Debug)]
pub struct ClipGroup { pub id: i64, pub name: String, pub item_count: usize }

// 在 file_gate 和 conn 同时持有期间构建和使用，包含已软删除记录及交叉引用。
#[derive(Default)]
struct ImageReferences(std::collections::HashMap<String, std::collections::HashSet<i64>>);

impl ImageReferences {
    fn load(conn: &Connection, root: &Path) -> Result<Self, String> {
        let mut refs = Self::default();
        let mut stmt = conn.prepare("SELECT id,image_path,thumb_path FROM clips WHERE image_path!='' OR thumb_path!=''").map_err(migration_error)?;
        let mut rows = stmt.query([]).map_err(migration_error)?;
        while let Some(row) = rows.next().map_err(migration_error)? {
            let id = row.get(0).map_err(migration_error)?;
            for index in [1, 2] {
                let raw = row.get_ref(index).map_err(migration_error)?.as_str().map_err(migration_error)?;
                if !raw.is_empty() && !crate::fs_guard::is_unc_like(Path::new(raw)) {
                    refs.0.entry(crate::fs_guard::normalize_local_key(&root.join(raw))).or_default().insert(id);
                }
            }
        }
        Ok(refs)
    }
}

fn group_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 24 { return Err("分组名称须为 1 到 24 个字符".into()); }
    Ok(name)
}

pub fn migrate_v06_schema(conn:&Connection)->rusqlite::Result<()> {
    ensure_column(conn,"hash_ver","INTEGER NOT NULL DEFAULT 0")?;
    conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_clips_migration ON clips(kind,hash_ver) WHERE hash_ver < 2")
}

#[derive(Debug)]
pub enum UpsertImageOutcome {
    Inserted {id:i64,image_path:PathBuf,need_ocr:bool},
    UpdatedVisible {id:i64,image_path:PathBuf,need_ocr:bool},
    AbsorbedSilent {id:i64},
}
pub fn migrate_v03_schema(conn: &Connection) -> rusqlite::Result<()> {
    let columns = conn.prepare("PRAGMA table_info(clips)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for column in ["top_pinned", "group_id", "use_count"] {
        if !columns.iter().any(|c| c == column) {
            conn.execute_batch(&format!("ALTER TABLE clips ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0"))?;
        }
    }
    conn.execute_batch("CREATE TABLE IF NOT EXISTS groups (
        id INTEGER PRIMARY KEY AUTOINCREMENT, eco_id TEXT NOT NULL DEFAULT '',
        name TEXT NOT NULL UNIQUE, sort_order INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS idx_clips_top_updated ON clips(deleted_at, top_pinned DESC, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_clips_group ON clips(group_id);")?;
    let has_eco_id: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('groups','main') WHERE name='eco_id')",
        [], |r| r.get(0),
    )?;
    if !has_eco_id {
        conn.execute_batch("ALTER TABLE main.groups ADD COLUMN eco_id TEXT NOT NULL DEFAULT ''")?;
    }
    Ok(())
}

pub fn migrate_v04_schema(conn: &Connection) -> rusqlite::Result<()> {
    let columns = conn.prepare("PRAGMA table_info(clips)")?
        .query_map([], |r|r.get::<_,String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for column in ["rich_flags", "is_sensitive"] {
        if !columns.iter().any(|c| c == column) {
            conn.execute_batch(&format!("ALTER TABLE clips ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0"))?;
        }
    }
    conn.execute_batch("CREATE TABLE IF NOT EXISTS clip_payloads (clip_id INTEGER PRIMARY KEY,
        html_blob BLOB NOT NULL DEFAULT X'', rtf_blob BLOB NOT NULL DEFAULT X'');
        CREATE TRIGGER IF NOT EXISTS clips_payload_delete AFTER DELETE ON clips BEGIN
            DELETE FROM clip_payloads WHERE clip_id=old.id; END;")
}

fn migration_error(err:impl std::fmt::Display)->String {err.to_string()}
fn decode_file(path:&Path)->Option<ClipboardSnapshot>{
    clipboard::image_snapshot(clipboard::read_image_bytes(path).ok()?,String::new(),String::new(),SourceTrust::Relay)
}
fn store_original(root:&Path,snapshot:&ClipboardSnapshot)->Result<PathBuf,String>{
    let ClipboardSnapshot::Image{raw_original,hash,rgba,width,height,..}=snapshot else {return Err("不是图像".into());};
    let images_dir = root.join("images");
    let fname = format!("{hash}.{}", raw_original.as_ref().map_or("png", |(_, ext)| *ext));
    let target = images_dir.join(&fname);
    if crate::fs_guard::is_strict_managed_child_file(&target, &images_dir, true) {
        return Ok(target);
    }
    if let Some((bytes, _)) = raw_original {
        crate::backup::write_managed_asset_bytes(&images_dir, &fname, true, bytes)
    } else {
        let buf: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_raw(*width, *height, rgba.clone())
                .ok_or_else(|| "构造 RGBA 图像缓冲区失败".to_string())?;
        let dyn_img = image::DynamicImage::ImageRgba8(buf);
        crate::backup::encode_png_to_managed_asset(&images_dir, &fname, true, &dyn_img)
    }
}
fn store_original_staged(staged:&mut StagedImageFilesGuard,snapshot:&ClipboardSnapshot)->Result<PathBuf,String>{
    let ClipboardSnapshot::Image{raw_original,hash,rgba,width,height,..}=snapshot else {return Err("不是图像".into());};
    let images_dir = staged.data_dir.join("images");
    let fname = format!("{hash}.{}", raw_original.as_ref().map_or("png", |(_, ext)| *ext));
    let target = images_dir.join(&fname);
    if crate::fs_guard::is_strict_managed_child_file(&target, &images_dir, true) {
        return Ok(target);
    }
    let bytes: std::borrow::Cow<'_, [u8]> = if let Some((bytes, _)) = raw_original {
        std::borrow::Cow::Borrowed(bytes.as_slice())
    } else {
        let buf: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_raw(*width, *height, rgba.clone())
                .ok_or_else(|| "构造 RGBA 图像缓冲区失败".to_string())?;
        let dyn_img = image::DynamicImage::ImageRgba8(buf);
        std::borrow::Cow::Owned(crate::backup::encode_png_bytes(&dyn_img)?)
    };
    staged.stage(&fname, &bytes, |path| {
        clipboard::detect_animated_format(&bytes).is_none()
            && matches!(decode_file(path), Some(ClipboardSnapshot::Image {
                hash: disk_hash, width: w, height: h, is_animated: false, ..
            }) if disk_hash == *hash && w == *width && h == *height)
    })
}
fn decode_image_bounded(path: &Path) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}
fn scaled_thumbnail(image: image::DynamicImage) -> image::DynamicImage {
    if image.width() > 360 || image.height() > 200 {
        image.resize(360, 200, FilterType::Triangle)
    } else {
        image
    }
}

fn shortcut_badges(value: &str) -> &str {
    match value {
        "hold_ctrl" | "always" => value,
        _ => "hide",
    }
}

fn thumb_content_matches(item: &ClipItem, current: &ClipItem) -> bool {
    if item.kind != current.kind || item.hash != current.hash || item.is_sensitive != current.is_sensitive {
        return false;
    }
    if item.kind == "image" && item.content.is_empty() {
        return current.image_path == item.image_path;
    }
    current.content == item.content
        || (item.content.chars().count() == 32768 && current.content.starts_with(&item.content))
}
fn authoritative(app:&str)->bool { !app.is_empty() && app!="EcoPaste导入" && !app.eq_ignore_ascii_case("litepaste") && !app.eq_ignore_ascii_case("litepaste.exe") && !clipboard::is_clipboard_relay_app(app) }
type FileHashCache=HashMap<[u8;32],(String,u32,u32,bool)>;
pub fn previous_dir(root: &Path) -> PathBuf {
    let mut name = root.file_name().unwrap_or_default().to_owned();
    name.push(".bak_prev");
    root.with_file_name(name)
}

fn recover_previous(root: &Path) -> Result<(), String> {
    let previous = previous_dir(root);
    if !previous.join("litepaste.db").is_file() || root.join("litepaste.db").try_exists().map_err(migration_error)? {
        return Ok(());
    }
    // 保留中断时留下的非数据库文件，绝不递归删除未知目录。
    if root.exists() {
        let partial = previous.with_extension(format!("interrupted-{}", Local::now().timestamp_millis()));
        fs::rename(root, partial).map_err(migration_error)?;
    }
    fs::rename(previous, root).map_err(migration_error)
}

pub fn configured_root(bootstrap: &Path) -> std::io::Result<Option<PathBuf>> {
    match fs::read_to_string(bootstrap.join("data_root.txt")) {
        Ok(raw) => Ok((!raw.trim().is_empty()).then(|| PathBuf::from(raw.trim()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// 只请求创建文件所需的目录访问权，不创建探针或修改时间戳。
pub fn writable_root(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS};
    if !path.is_absolute() || !path.is_dir() || fs::OpenOptions::new()
        .access_mode(FILE_ADD_FILE.0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0).open(path).is_err() {
        return false;
    }
    let db = path.join("litepaste.db");
    match db.try_exists() {
        Ok(false) => true,
        Ok(true) => fs::OpenOptions::new().write(true).open(db).is_ok(),
        Err(_) => false,
    }
}

fn quarantine(root: &Path) -> Result<String, String> {
    let mut stamp = Local::now().timestamp_millis();
    while ["", "-wal", "-shm"].iter().any(|suffix| root.join(format!("litepaste.db.corrupt-{stamp}{suffix}")).exists()) {
        stamp += 1;
    }
    let name = format!("litepaste.db.corrupt-{stamp}");
    let mut moved = Vec::new();
    for suffix in ["-wal", "-shm", ""] {
        let src = root.join(format!("litepaste.db{suffix}"));
        let dest = root.join(format!("{name}{suffix}"));
        if let Err(e) = fs::rename(&src, &dest) {
            if !suffix.is_empty() && e.kind() == std::io::ErrorKind::NotFound { continue; }
            for (from, to) in moved.into_iter().rev() { fs::rename(to, from).map_err(migration_error)?; }
            return Err(e.to_string());
        }
        moved.push((src, dest));
    }
    Ok(name)
}

impl Storage {
    /// 检测程序同级目录是否存在 `portable.txt` 或 `portable.flag`（真便携模式：数据与配置均保存在程序目录内）
    pub fn portable_root() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        if dir.join("portable.txt").is_file() || dir.join("portable.flag").is_file() {
            Some(dir.to_path_buf())
        } else {
            None
        }
    }

    /// 打开或初始化本地数据库与图片缓存目录
    pub fn open() -> Result<Self, String> {
        // 只有生产入口探测旧版本默认资源根，注入环境只使用显式导入的目录。
        if let Some(modern) = std::env::var_os("LOCALAPPDATA")
            .and_then(|p| detect_modern_ecopaste_root_at(&PathBuf::from(p).join("com.ayangweb.eco-paste")))
        {
            Self::register_trusted_ecopaste_root(&modern, None);
        }
        if let Some(legacy) = detect_ecopaste_data_dir() {
            Self::register_trusted_ecopaste_root(&legacy, None);
        }
        Self::open_with_env(StoragePaths {
            bootstrap: Self::bootstrap_dir()?,
            config_dir: Some(Self::app_config_dir()?),
        }, crate::runtime_state::PAUSE.clone())
    }

    pub fn open_with_env(paths: StoragePaths, pause: Arc<PauseState>) -> Result<Self, String> {
        let cfg_dir = paths.config_dir.clone().ok_or("缺少配置目录")?;
        crate::backup::reconcile_pending_relocation_for_startup(&paths.bootstrap, Some(&cfg_dir))?;
        let mut storage = Self::open_bootstrap(&paths.bootstrap)?;
        storage.paths = paths;
        storage.pause = pause;
        if !storage.is_degraded_fallback() {
            let is_custom = storage.is_custom_data_dir();
            let _files = storage.file_gate.lock().map_err(migration_error)?;
            if let Ok(conn) = storage.conn.lock() {
                let (untrusted, warn) = crate::backup::reconcile_startup_machine_policy(
                    &conn,
                    &cfg_dir,
                    is_custom,
                );
                if untrusted {
                    storage.policy_untrusted.store(true, Ordering::Release);
                }
                if warn.is_some() && storage.warning.is_none() {
                    storage.warning = warn;
                }
                if storage.warning.is_none() {
                    crate::backup::retry_cleanup_with_conn(&storage.data_dir(), Some(&conn), !is_custom);
                }
            }
        }
        if !storage.pause.is_capture_paused() && !storage.is_degraded_fallback() && !storage.is_policy_untrusted() {
            let _ = storage.run_phase_a_fast_clean();
            if storage.repair_relay_file_images_v1().is_err() {
                crate::diagnostics::event("storage", "cleanup", "failed", 1);
            }
        }
        // 隔离重建或离线时，启动清理不裁决旧实例的图片凭证。
        let sweep_assets = storage.warning.is_none() && !storage.is_degraded_fallback();
        storage.purge_deleted_inner(300_000, 200, sweep_assets, None)?;
        Ok(storage)
    }

    pub fn legacy_vision_origin(&self) -> Option<String> {
        if self.is_degraded_fallback() || self.is_policy_untrusted() || self.startup_warning().is_some() { return None; }
        let url: String = self.conn.lock().ok()?.query_row(
            "SELECT value FROM settings WHERE key='ocr_vision_url'", [], |row| row.get(0)
        ).ok()?;
        crate::ocr::vision::endpoint_origin(&url).ok()
    }

    pub fn startup_warning(&self) -> Option<String> { self.warning.clone() }
    pub fn is_degraded_fallback(&self) -> bool { self.degraded.load(Ordering::Acquire) }
    pub fn is_policy_untrusted(&self) -> bool { self.policy_untrusted.load(Ordering::Acquire) }
    pub fn clear_degraded_fallback(&self) { self.degraded.store(false, Ordering::Release); }
    #[cfg(test)]
    pub fn set_degraded_for_test(&self, val: bool) {
        self.degraded.store(val, Ordering::Release);
    }

    pub fn open_bootstrap(bootstrap: &Path) -> Result<Self, String> {
        if let Some(root) = Self::resolve_data_root(bootstrap) {
            if root == bootstrap {
                return Self::open_at(root);
            }
            // 盘符可能在权限检查与实际打开之间失效。
            if let Ok(mut store) = Self::open_at(root) {
                store.paths.bootstrap = bootstrap.to_owned();
                return Ok(store);
            }
        }
        let temp = std::env::temp_dir().join(format!("LitePaste-offline-fallback-{}-{}", std::process::id(), Local::now().timestamp_nanos_opt().unwrap_or_default()));
        fs::create_dir(&temp).map_err(migration_error)?;
        let mut store = Self::open_at(temp)?;
        store.paths.bootstrap = bootstrap.to_owned();
        store.degraded.store(true, Ordering::Release);
        store.warning = Some("自定义数据目录当前不可用，已进入临时保护模式，请检查磁盘或重新指定目录".into());
        crate::diagnostics::event("storage", "fallback", "unavailable", 0);
        Ok(store)
    }

    pub fn open_at(data_dir: PathBuf) -> Result<Self, String> {
        recover_previous(&data_dir)?;
        if data_dir.exists() {
            crate::fs_guard::ensure_dir_not_reparse(&data_dir, "数据目录")?;
        }
        let app_icons_dir = data_dir.join("app_icons");
        fs::create_dir_all(&app_icons_dir).map_err(|e| e.to_string())?;
        crate::fs_guard::ensure_dir_not_reparse(&app_icons_dir, "受管图标目录")?;
        let images_dir = data_dir.join("images");
        fs::create_dir_all(&images_dir).map_err(|e| format!("创建数据目录失败: {e}"))?;
        crate::fs_guard::ensure_dir_not_reparse(&images_dir, "受管图片目录")?;
        crate::backup::ensure_managed_root_marker(&data_dir)?;

        let db_path = data_dir.join("litepaste.db");
        let mut warning = None;
        let conn = match Self::open_connection(&db_path) {
            Ok(conn) => conn,
            Err(e) if matches!(e.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)) => {
                let name = quarantine(&data_dir)?;
                crate::diagnostics::event("storage", "quarantine", "corrupt", 1);
                warning = Some(format!("数据库已损坏，原文件已保全为 {name}，已创建新数据库"));
                Self::open_connection(&db_path).map_err(migration_error)?
            }
            Err(e) => return Err(e.to_string()),
        };
        let storage = Self {
            warning,
            degraded: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            paths: StoragePaths { bootstrap: data_dir.clone(), config_dir: None },
            pause: Arc::default(),
            policy_untrusted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            conn: Arc::new(Mutex::new(conn)),
            root: Arc::new(RwLock::new(data_dir)),
            file_gate: Arc::new(Mutex::new(())),
            phase_b_wake: Default::default(),
            generation: Arc::new(AtomicU64::new(0)),
        };
        // 旧版本可能留下敏感截图缓存，或上次因文件占用未删完。此时尚未发布 Storage。
        {
            let conn = storage.conn.lock().map_err(migration_error)?;
            storage.retry_masked_thumbnail_cleanup(&conn);
        }
        Ok(storage)
    }

    pub fn open_connection(db_path: &Path) -> rusqlite::Result<Connection> {
        use rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
        if let Ok(meta) = fs::metadata(db_path) {
            if meta.is_file() && meta.len() > 0 {
                use std::io::Read;
                let mut hdr = [0u8; 16];
                let valid = fs::File::open(db_path)
                    .and_then(|mut f| f.read_exact(&mut hdr))
                    .is_ok()
                    && &hdr == b"SQLite format 3\0";
                if !valid {
                    return Err(rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_NOTADB),
                        None,
                    ));
                }
            }
        }
        let conn = Connection::open(db_path)?;
        // 校验或迁移失败时保留 WAL，避免关闭最后一个句柄时自动检查点清理。
        conn.set_db_config(SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        let ok: String = conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        if ok != "ok" {
            return Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT), None));
        }

        // 开启 WAL 模式降低读写锁竞争，减少磁盘同步开销
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 3000;
             PRAGMA temp_store = MEMORY;
             CREATE TABLE IF NOT EXISTS clips (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 kind TEXT NOT NULL,
                 content TEXT NOT NULL,
                 preview TEXT NOT NULL,
                 ocr_text TEXT NOT NULL DEFAULT '',
                 note TEXT NOT NULL DEFAULT '',
                 sub_kind TEXT NOT NULL DEFAULT '',
                 source_exe TEXT NOT NULL DEFAULT '',
                 deleted_at INTEGER NOT NULL DEFAULT 0,
                 hash TEXT NOT NULL UNIQUE,
                 image_path TEXT NOT NULL DEFAULT '',
                 thumb_path TEXT NOT NULL DEFAULT '',
                 width INTEGER NOT NULL DEFAULT 0,
                 height INTEGER NOT NULL DEFAULT 0,
                 char_count INTEGER NOT NULL DEFAULT 0,
                 source_app TEXT NOT NULL DEFAULT '',
                 pinned INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_clips_updated ON clips(updated_at DESC);
             CREATE INDEX IF NOT EXISTS idx_clips_kind ON clips(kind);
             CREATE TABLE IF NOT EXISTS settings (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )?;
        initialize_search(&conn)?;
        migrate_v03_schema(&conn)?;
        migrate_v04_schema(&conn)?;
        migrate_v06_schema(&conn)?;
        Self::ensure_db_instance_id(&conn)?;
        conn.set_db_config(SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)?;
        Ok(conn)
    }

    pub fn save_window_geometry(
        &self,
        last_x: i32,
        last_y: i32,
        win_width: i32,
        win_height: i32,
        mark_dip_migrated: bool,
    ) -> Result<(), String> {
        if self.pause.is_maintenance_paused() || self.is_degraded_fallback() {
            return Ok(());
        }
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        for (k, v) in [
            ("last_x", last_x.to_string()),
            ("last_y", last_y.to_string()),
            ("win_width", win_width.to_string()),
            ("win_height", win_height.to_string()),
        ] {
            tx.execute(
                "INSERT INTO settings(key, value) VALUES(?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )
            .map_err(|e| e.to_string())?;
        }
        if mark_dip_migrated {
            tx.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES('window_size_dip', '1')",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn migrate_window_dip(&self, settings: &mut AppSettings, scale: f32) -> Result<(), String> {
        let migrated = self.conn.lock().map_err(|e| e.to_string())?
            .query_row("SELECT value FROM settings WHERE key = 'window_size_dip'", [], |r| r.get::<_, String>(0)).is_ok();
        if !migrated {
            if settings.win_width > 1000 { settings.win_width = (settings.win_width as f32 / scale).round() as i32; }
            if settings.win_height > 1000 { settings.win_height = (settings.win_height as f32 / scale).round() as i32; }
            if settings.win_width <= 0 { settings.win_width = 380; }
            if settings.win_height <= 0 { settings.win_height = 600; }
            self.save_window_geometry(
                settings.last_x,
                settings.last_y,
                settings.win_width,
                settings.win_height,
                true,
            )?;
        }
        Ok(())
    }

    /// 返回本地数据根目录路径
    fn pre_v06_snapshot(&self,conn:&Connection)->Result<(),String>{
        let root=self.data_dir();let local=root.join("litepaste.pre_v06.db.bak");
        let parent=root.parent().map(|dir|dir.join("litepaste.pre_v06.db.bak"));
        if local.is_file() || parent.as_ref().is_some_and(|p|p.is_file()){return Ok(());}
        let create=|backup:&Path|->Result<(),String>{let temp=backup.with_extension("bak.partial");
            if temp.exists(){fs::remove_file(&temp).map_err(migration_error)?;}
            conn.execute("VACUUM INTO ?1",[temp.to_string_lossy().as_ref()]).map_err(migration_error)?;fs::rename(temp,backup).map_err(migration_error)
        };
        if parent.as_ref().is_some_and(|p|create(p).is_ok()){return Ok(());}create(&local)
    }
    pub fn run_phase_a_fast_clean(&self)->Result<usize,String>{
        fn paths_in(content:&str)->impl Iterator<Item=&str> {content.lines().map(str::trim).filter(|p|!p.is_empty())}
        let files=self.file_gate.lock().map_err(migration_error)?;
        let generation=self.generation();
        let rows={let conn=self.conn.lock().map_err(migration_error)?;let mut stmt=conn.prepare("SELECT id,content,thumb_path,pinned=0 AND top_pinned=0 AND trim(note)='' AND group_id=0,hash_ver FROM clips WHERE kind='files' AND hash_ver < 2").map_err(migration_error)?;
            let rows=stmt.query_map([],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,bool>(3)?,r.get::<_,i64>(4)?))).map_err(migration_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(migration_error)?;
            if rows.iter().any(|(_,content,_,eligible,ver)|{let mut paths=paths_in(content);*ver==0 && *eligible && paths.next().is_some_and(clipboard::is_ephemeral_clipboard_image) && paths.next().is_none()}) || conn.query_row("SELECT EXISTS(SELECT 1 FROM clips WHERE kind='image' AND hash_ver=0 AND hash_ver < 2)",[],|r|r.get::<_,bool>(0)).map_err(migration_error)?{self.pre_v06_snapshot(&conn)?;}rows};
        if rows.is_empty(){return Ok(0);}
        let root=self.data_dir();let mut plans=Vec::new();
        for (id,content,thumb,eligible,ver) in rows {let paths:Vec<_>=paths_in(&content).map(str::to_owned).collect();let clean=Self::format_files_preview(&paths);
            let ephemeral=eligible && paths.len()==1 && clipboard::is_ephemeral_clipboard_image(&paths[0]);
            let missing=if ver==1 { ephemeral } else { ephemeral && Path::new(&paths[0]).try_exists().ok()==Some(false) };
            let promote=if ver==0 && ephemeral && !missing {
                if let Some(snapshot @ ClipboardSnapshot::Image{..})=decode_file(Path::new(&paths[0])) {
                    let path=store_original(&root,&snapshot)?;let ClipboardSnapshot::Image{hash,width,height,..}=snapshot else {unreachable!()};
                    let nearby={let conn=self.conn.lock().map_err(migration_error)?;
                        let mut stmt=conn.prepare("SELECT id,image_path FROM clips WHERE kind='image' AND deleted_at=0 AND hash_ver!=2 AND width=?1 AND height=?2 AND abs(created_at-(SELECT created_at FROM clips WHERE id=?3))<=15000").map_err(migration_error)?;
                        let rows=stmt.query_map(params![width,height,id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).map_err(migration_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(migration_error)?;rows};
                    let mut candidates=vec![id];for (candidate,original) in nearby {if matches!(decode_file(&root.join(original)),Some(ClipboardSnapshot::Image{hash:other,..}) if other==hash){candidates.push(candidate);}}
                    Some((hash,width,height,path,candidates))
                }else{None}
            }else{None};
            plans.push((id,clean,thumb,missing,promote,ver));
        }
        let mut garbage=Vec::new();let mut changed=0;
        {let mut conn=self.conn.lock().map_err(migration_error)?;let tx=conn.transaction().map_err(migration_error)?;
        for (id,preview,thumb,missing,promote,ver) in plans {
            let eligible=tx.query_row("SELECT pinned=0 AND top_pinned=0 AND trim(note)='' AND group_id=0 FROM clips WHERE id=?1 AND kind='files' AND hash_ver < 2",[id],|r|r.get::<_,bool>(0)).optional().map_err(migration_error)?;if eligible.is_none(){continue;}
            if missing && eligible==Some(true) {tx.execute("DELETE FROM clips WHERE id=?1",[id]).map_err(migration_error)?;garbage.push(thumb);}
            else if let Some((hash,width,height,path,candidates))=promote.filter(|_|eligible==Some(true)) {
                tx.execute("UPDATE clips SET kind='image',content=?2,image_path=?2,preview=?3,width=?4,height=?5,char_count=0,hash_ver=2 WHERE id=?1",params![id,path.to_string_lossy(),format!("图片 {width} × {height}"),width,height]).map_err(migration_error)?;
                Self::merge_images(&tx,&root,&hash,width,height,&candidates,&mut garbage).map_err(migration_error)?;
            }else{tx.execute("UPDATE clips SET preview=?1,hash_ver=?2 WHERE id=?3",params![preview,if ver==1 {3} else {2},id]).map_err(migration_error)?;}changed+=1;
        }tx.commit().map_err(migration_error)?;}
        if !garbage.is_empty() && !self.pause.is_maintenance_paused() && self.generation()==generation {
            if let Ok(conn)=self.conn.lock() {
                if let Ok(refs)=ImageReferences::load(&conn,&self.data_dir()) {
                    for path in garbage { let _=self.remove_managed_file_locked(&path,None,Some(generation),&refs); }
                }
            }
        }
        drop(files);Ok(changed)
    }
    fn merge_images(conn:&Connection,root:&Path,hash:&str,width:u32,height:u32,candidates:&[i64],garbage:&mut Vec<String>)->rusqlite::Result<Vec<(i64,i64)>>{
        let mut ids=candidates.to_vec();if let Some(id)=conn.query_row("SELECT id FROM clips WHERE hash=?1",[hash],|r|r.get(0)).optional()? {if !ids.contains(&id){ids.push(id);}}
        let mut rows=Vec::new();for id in ids {if let Some(row)=conn.query_row("SELECT deleted_at,source_app,created_at,source_exe,image_path,thumb_path,pinned,top_pinned,is_sensitive,use_count,updated_at,group_id,note,ocr_text,rich_flags FROM clips WHERE id=?1",[id],|r|Ok((id,r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?,r.get::<_,i64>(6)?,r.get::<_,i64>(7)?,r.get::<_,i64>(8)?,r.get::<_,i64>(9)?,r.get::<_,i64>(10)?,r.get::<_,i64>(11)?,r.get::<_,String>(12)?,r.get::<_,String>(13)?,r.get::<_,i64>(14)?))).optional()? {rows.push(row);}}
        if rows.iter().any(|row| row.1 == 1) { return Ok(vec![]); }
        rows.sort_by_key(|r|(r.1!=0,!authoritative(&r.2),r.3,r.0));let Some(first)=rows.first() else{return Ok(vec![]);};let winner=first.0;
        let source=rows.iter().find(|r|authoritative(&r.2)).or_else(||rows.iter().find(|r|!r.2.is_empty())).unwrap_or(first);
        let choose=|thumb:bool|{rows.iter().map(|r|if thumb{&r.6}else{&r.5}).filter(|p|!p.is_empty()).map(|p|root.join(p)).filter(|p|!crate::fs_guard::is_unc_like(p) && p.is_file()).min_by_key(|p|!clipboard::path_under_dir(p,&root.join("images"))).map(|p|p.to_string_lossy().into_owned()).unwrap_or_else(||if thumb{first.6.clone()}else{first.5.clone()})};let image=choose(false);
        let thumb=if rows.iter().any(|row|row.9!=0){String::new()}else{choose(true)};
        let mut notes=Vec::new();for row in &rows {if !row.13.trim().is_empty() && !notes.contains(&row.13.as_str()){notes.push(row.13.as_str());}for path in [&row.5,&row.6]{if !path.is_empty() && path!=&image && path!=&thumb {garbage.push(path.clone());}}}
        let losers:Vec<_>=rows.iter().skip(1).map(|r|r.0).collect();for id in &losers {conn.execute("DELETE FROM clips WHERE id=?1",[id])?;}
        let mut ocr = Vec::new();
        for row in &rows {
            if !row.14.trim().is_empty() && !ocr.contains(&row.14.as_str()) {
                ocr.push(row.14.as_str());
            }
        }
        conn.execute("UPDATE clips SET hash=?1,hash_ver=2,content=?2,image_path=?2,thumb_path=?3,width=?4,height=?5,source_app=?6,source_exe=?7,deleted_at=?8,pinned=?9,top_pinned=?10,is_sensitive=?11,use_count=?12,created_at=?13,updated_at=?14,group_id=?15,note=?16,ocr_text=?17,rich_flags=?18,preview=?19 WHERE id=?20",params![hash,image,thumb,width,height,source.2,source.4,rows.iter().map(|r|r.1).min(),rows.iter().map(|r|r.7).max(),rows.iter().map(|r|r.8).max(),rows.iter().map(|r|r.9).max(),rows.iter().map(|r|r.10).max(),rows.iter().map(|r|r.3).min(),rows.iter().map(|r|r.11).max(),rows.iter().map(|r|r.12).find(|v|*v!=0).unwrap_or(0),notes.join(" | "),ocr.join("\n"),rows.iter().fold(0,|flags,r|flags|r.15),format!("图片 {width} × {height}"),winner])?;Ok(losers.into_iter().map(|id|(id,winner)).collect())
    }
    pub fn run_phase_b_batch(&self,batch_size:usize,cache:&mut FileHashCache)->Result<(usize,Vec<(i64,i64)>),String>{
        if self.pause.is_maintenance_paused() { return Ok((0, vec![])); }
        let generation=self.generation();let root=self.data_dir();let cutoff=Local::now().timestamp_millis()-30_000;
        let rows={let conn=self.conn.lock().map_err(migration_error)?;let mut stmt=conn.prepare("WITH eligible AS (SELECT id,width,height,image_path,hash,hash_ver FROM clips WHERE kind='image' AND hash_ver=0 AND deleted_at=0 AND (created_at<=?1 OR trim(ocr_text)!='')), buckets AS (SELECT width,height,count(*) n,sum(hash_ver=0) legacy FROM eligible GROUP BY width,height HAVING legacy>0), ranked AS (SELECT *,coalesce(sum(min(n,?2)) OVER (ORDER BY (n>1) DESC,width,height ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING),0) prior FROM buckets) SELECT c.id,c.image_path,c.hash FROM eligible c JOIN ranked b USING(width,height) WHERE (b.prior=0 OR b.prior+b.n<=?2) AND (b.n<=?2 OR c.hash_ver=0) ORDER BY b.prior,c.hash_ver,c.id LIMIT ?2").map_err(migration_error)?;
            let rows=stmt.query_map(params![cutoff,batch_size],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).map_err(migration_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(migration_error)?;if !rows.is_empty(){self.pre_v06_snapshot(&conn)?;}rows};
        if rows.is_empty(){return Ok((0,vec![]));}
        let mut decoded=Vec::new();{let _heavy=crate::runtime_state::HEAVY_LOCK.lock().map_err(migration_error)?;
        if self.pause.is_maintenance_paused() || self.generation()!=generation { return Ok((0, vec![])); }
        for (id,path,old_hash) in rows {let disk=root.join(&path);
            let value=(|| {let mut file=fs::File::open(&disk).ok()?;let mut digest=Sha256::new();std::io::copy(&mut file,&mut digest).ok()?;
                let key:[u8;32]=digest.finalize().into();if let Some(hit)=cache.get(&key){return Some(hit.clone());}
                let ClipboardSnapshot::Image{hash,width,height,is_animated,..}=decode_file(&disk)? else{return None;};
                let entry=(hash,width,height,is_animated);cache.insert(key,entry.clone());Some(entry)
            })();decoded.push((id,path,old_hash,value));}}
        let files=self.file_gate.lock().map_err(migration_error)?;if self.pause.is_maintenance_paused() || self.generation()!=generation{return Ok((0,vec![]));}
        let mut garbage=Vec::new();let mut losers=Vec::new();let mut count=0;
        {let mut conn=self.conn.lock().map_err(migration_error)?;let tx=conn.transaction().map_err(migration_error)?;let mut groups=BTreeMap::new();
        for (id,path,old_hash,value) in decoded {if !tx.query_row("SELECT EXISTS(SELECT 1 FROM clips WHERE id=?1 AND image_path=?2 AND hash=?3 AND deleted_at=0 AND hash_ver=0)",params![id,path,old_hash],|r|r.get::<_,bool>(0)).map_err(migration_error)?{continue;}
            if let Some((hash,width,height,_))=value {groups.entry((hash,width,height)).or_insert_with(Vec::new).push(id);}else{count+=tx.execute("UPDATE clips SET hash_ver=1 WHERE id=?1",[id]).map_err(migration_error)?;}}
        for ((hash,width,height),ids) in groups {
            let mut check=tx.prepare("SELECT created_at,ocr_text,deleted_at FROM clips WHERE hash=?1 OR id=?2").map_err(migration_error)?;
            let mut hot=false;
            for id in &ids {let mut rows=check.query(params![hash,id]).map_err(migration_error)?;while let Some(row)=rows.next().map_err(migration_error)? {
                if row.get::<_,i64>(2).map_err(migration_error)? == 1 { hot=true; break; }
                if row.get::<_,i64>(2).map_err(migration_error)?==0 && row.get::<_,i64>(0).map_err(migration_error)?>cutoff && row.get::<_,String>(1).map_err(migration_error)?.trim().is_empty(){hot=true;break;}
            }if hot{break;}}
            if hot{continue;}count+=ids.len();losers.extend(Self::merge_images(&tx,&root,&hash,width,height,&ids,&mut garbage).map_err(migration_error)?);}tx.commit().map_err(migration_error)?;}
        if !garbage.is_empty() && !self.pause.is_maintenance_paused() && self.generation()==generation {
            if let Ok(conn)=self.conn.lock() {
                if let Ok(refs)=ImageReferences::load(&conn,&self.data_dir()) {
                    for path in garbage { let _=self.remove_managed_file_locked(&path,None,Some(generation),&refs); }
                }
            }
        }
        drop(files);Ok((count,losers))
    }
    pub fn spawn_phase_b_worker(&self,changed:impl Fn(u64,Vec<(i64,i64)>)+Send+'static){
        let (sender,receiver)=std::sync::mpsc::sync_channel(1);*self.phase_b_wake.lock().unwrap_or_else(|e| e.into_inner())=Some(sender);
        let mut store=self.clone();
        // 不在工作线程内持有 sender 所在的 Arc，避免引用环阻止外部 Storage 释放后线程退出。
        store.phase_b_wake=Arc::default();
        let _=std::thread::Builder::new().name("litepaste-phase-b".into()).spawn(move ||{
            use std::sync::mpsc::RecvTimeoutError;
            use std::time::Duration;
            std::thread::sleep(Duration::from_millis(1500));let mut cache=HashMap::new();
            loop {let generation=store.generation();match store.run_phase_b_batch(14,&mut cache){
                Ok((0,_))|Err(_)=>{let hot=store.conn.lock().ok().and_then(|conn|conn.query_row("SELECT EXISTS(SELECT 1 FROM clips WHERE kind='image' AND hash_ver=0 AND deleted_at=0)",[],|r|r.get::<_,bool>(0)).ok()).unwrap_or(false);
                    if hot {if matches!(receiver.recv_timeout(Duration::from_secs(30)),Err(RecvTimeoutError::Disconnected)){break;}}
                    else if receiver.recv().is_err(){break;}
                    cache.clear();},
                Ok((_,ids))=>{if !ids.is_empty(){changed(generation,ids);}std::thread::sleep(Duration::from_millis(40));}}}});
    }
    pub fn wake_phase_b(&self){if let Some(sender)=self.phase_b_wake.lock().unwrap_or_else(|e| e.into_inner()).as_ref(){let _=sender.try_send(());}}
    pub fn data_dir(&self) -> PathBuf { self.root.read().unwrap_or_else(|e| e.into_inner()).clone() }
    pub fn is_custom_data_dir(&self) -> bool {
        if self.is_degraded_fallback() {
            return true;
        }
        !crate::fs_guard::same_local_path(&self.data_dir(), &self.paths.bootstrap)
    }
    pub fn data_dir_mode_label(&self) -> &'static str {
        if self.is_degraded_fallback() {
            "临时保护目录"
        } else if self.is_custom_data_dir() {
            "自定义目录"
        } else if Self::portable_root().is_some() {
            "便携默认目录"
        } else {
            "默认目录"
        }
    }
    pub fn generation(&self) -> u64 { self.generation.load(Ordering::Acquire) }
    pub fn resolve_data_root(bootstrap: &Path) -> Option<PathBuf> {
        if crate::backup::relocation_blocks_startup(bootstrap) {
            return None;
        }
        let Some(path) = configured_root(bootstrap).ok()? else { return Some(bootstrap.to_path_buf()); };
        // 盘符可能已被其他卷复用，恢复旧库和检查写权限前先核对卷身份。
        if !path.is_absolute() || !crate::backup::verify_configured_root_volume(bootstrap, &path) {
            return None;
        }
        recover_previous(&path).ok()?;
        writable_root(&path).then_some(path)
    }
    pub fn bootstrap_dir() -> Result<PathBuf, String> {
        if let Some(root) = Self::portable_root() {
            return Ok(root.join("data"));
        }
        ProjectDirs::from("dev", "LitePaste", "LitePaste")
            .map(|p| p.data_local_dir().to_path_buf())
            .ok_or_else(|| "无法定位引导目录".into())
    }
    /// 返回独立于 data/ 的配置根目录（用于存放 DPAPI 加密凭据，不随数据覆盖恢复或明文备份导出）
    pub fn app_config_dir() -> Result<PathBuf, String> {
        if let Some(root) = Self::portable_root() {
            return Ok(root.join("config"));
        }
        ProjectDirs::from("dev", "LitePaste", "LitePaste")
            .map(|p| p.config_local_dir().to_path_buf())
            .ok_or_else(|| "无法定位本地配置目录".into())
    }

    fn apply_setting_kv(s: &mut AppSettings, k: &str, v: String) {
        match k {
            "theme_mode" => s.theme_mode = v,
            "prefs_tab_last" => s.prefs_tab_last = v,
            "window_position" => s.window_position = v,
            "last_x" => s.last_x = v.parse().unwrap_or(i32::MIN),
            "last_y" => s.last_y = v.parse().unwrap_or(i32::MIN),
            "win_width" => s.win_width = v.parse().unwrap_or(0),
            "win_height" => s.win_height = v.parse().unwrap_or(0),
            "confirm_delete" => s.confirm_delete = v == "1",
            "blur_auto_hide" => s.blur_auto_hide = v == "1",
            "show_taskbar_icon" => s.show_taskbar_icon = v == "1",
            "default_focus_search" => s.default_focus_search = v == "1",
            "auto_clear_search" => s.auto_clear_search = v == "1",
            "back_top_on_show" => s.back_top_on_show = v == "1",
            "show_all_on_show" => s.show_all_on_show = v == "1",
            "auto_paste" => s.auto_paste = v,
            "enable_ocr" => s.enable_ocr = v == "1",
            "ocr_backend" => {
                s.ocr_backend = match v.as_str() {
                    "local_onnx" | "win_native" | "openai_vision" => v,
                    _ => "local_onnx".to_string(),
                }
            }
            "ocr_model_dir" => s.ocr_model_dir = v,
            "ocr_rapidocr_exe" => s.ocr_rapidocr_exe = v,
            "ocr_vision_url" => s.ocr_vision_url = v,
            "ocr_vision_model" => s.ocr_vision_model = v,
            "ocr_vision_prompt" => s.ocr_vision_prompt = v,
            "ocr_vision_auto" => s.ocr_vision_auto = v == "1",
            "sort_mode" => s.sort_mode = v,
            "wake_hotkey" => {
                if let Ok(c) = crate::shortcuts::parse_combo_for_scope(
                    &v,
                    crate::shortcuts::ShortcutScope::Global,
                ) {
                    s.wake_hotkey = crate::shortcuts::format_combo(c.key, c.modifiers);
                }
            }
            "settings_hotkey" => {
                if let Ok(c) = crate::shortcuts::parse_combo_for_scope(
                    &v,
                    crate::shortcuts::ShortcutScope::Global,
                ) {
                    s.settings_hotkey = crate::shortcuts::format_combo(c.key, c.modifiers);
                } else {
                    s.settings_hotkey.clear();
                }
            }
            "pause_hotkey" => {
                if let Ok(c) = crate::shortcuts::parse_combo_for_scope(
                    &v,
                    crate::shortcuts::ShortcutScope::Global,
                ) {
                    s.pause_hotkey = crate::shortcuts::format_combo(c.key, c.modifiers);
                } else {
                    s.pause_hotkey.clear();
                }
            }
            "copy_sound" => s.copy_sound = v == "1",
            "run_as_admin" => s.run_as_admin = v == "1",
            "auto_check_update" => s.auto_check_update = v == "1",
            "secret_policy" => s.secret_policy = if v == "skip" { v } else { "off".into() },
            "excluded_apps" => s.excluded_apps = v,
            "auto_favorite_on_note" => s.auto_favorite_on_note = v == "1",
            "auto_sort_on_paste" => s.auto_sort_on_paste = v == "1",
            "max_history" => s.max_history = v.parse().unwrap_or(0),
            "retention_days" => s.retention_days = v.parse().unwrap_or(0),
            "single_click_paste" => s.single_click_paste = v == "1",
            "shortcut_badges" => s.shortcut_badges = shortcut_badges(&v).into(),
            "mask_with_note" => s.mask_with_note = v != "0",
            "prevent_capture" => s.prevent_capture = v == "1",
            "card_density" => {
                s.card_density = match v.as_str() {
                    "comfortable" | "compact" => v,
                    _ => "comfortable".to_string(),
                }
            }
            "renderer_backend" => {
                s.renderer_backend = match v.as_str() {
                    "wgpu" | "tiny-skia" => v,
                    _ => "tiny-skia".into(),
                }
            }
            "window_backdrop" => {
                s.window_backdrop = match v.as_str() {
                    "mica" | "acrylic" | "solid" => v,
                    _ => "mica".to_string(),
                }
            }
            other => {
                let _ = s.panel_shortcuts.load_setting_key(other, &v);
            }
        }
    }

    fn all_setting_pairs(s: &AppSettings) -> Vec<(&'static str, String)> {
        let base = [
            ("confirm_delete", if s.confirm_delete { "1" } else { "0" }.to_string()),
            ("theme_mode", s.theme_mode.clone()),
            ("prefs_tab_last", s.prefs_tab_last.clone()),
            ("window_position", s.window_position.clone()),
            ("last_x", s.last_x.to_string()),
            ("last_y", s.last_y.to_string()),
            ("win_width", s.win_width.to_string()),
            ("win_height", s.win_height.to_string()),
            ("blur_auto_hide", if s.blur_auto_hide { "1" } else { "0" }.to_string()),
            ("show_taskbar_icon", if s.show_taskbar_icon { "1" } else { "0" }.to_string()),
            ("default_focus_search", if s.default_focus_search { "1" } else { "0" }.to_string()),
            ("auto_clear_search", if s.auto_clear_search { "1" } else { "0" }.to_string()),
            ("back_top_on_show", if s.back_top_on_show { "1" } else { "0" }.to_string()),
            ("show_all_on_show", if s.show_all_on_show { "1" } else { "0" }.to_string()),
            ("auto_paste", s.auto_paste.clone()),
            ("enable_ocr", if s.enable_ocr { "1" } else { "0" }.to_string()),
            ("ocr_backend", s.ocr_backend.clone()),
            ("ocr_model_dir", s.ocr_model_dir.clone()),
            ("ocr_rapidocr_exe", s.ocr_rapidocr_exe.clone()),
            ("ocr_vision_url", s.ocr_vision_url.clone()),
            ("ocr_vision_model", s.ocr_vision_model.clone()),
            ("ocr_vision_prompt", s.ocr_vision_prompt.clone()),
            ("ocr_vision_auto", if s.ocr_vision_auto { "1" } else { "0" }.to_string()),
            ("sort_mode", s.sort_mode.clone()),
            ("wake_hotkey", s.wake_hotkey.clone()),
            ("settings_hotkey", s.settings_hotkey.clone()),
            ("pause_hotkey", s.pause_hotkey.clone()),
            ("copy_sound", if s.copy_sound { "1" } else { "0" }.into()),
            ("run_as_admin", if s.run_as_admin { "1" } else { "0" }.into()),
            ("auto_check_update", if s.auto_check_update { "1" } else { "0" }.into()),
            ("secret_policy", if s.secret_policy == "skip" { "skip" } else { "off" }.into()),
            ("excluded_apps", s.excluded_apps.clone()),
            ("auto_favorite_on_note", if s.auto_favorite_on_note { "1" } else { "0" }.into()),
            ("auto_sort_on_paste", if s.auto_sort_on_paste { "1" } else { "0" }.to_string()),
            ("max_history", s.max_history.to_string()),
            ("retention_days", s.retention_days.to_string()),
            ("single_click_paste", if s.single_click_paste { "1" } else { "0" }.to_string()),
            ("shortcut_badges", shortcut_badges(&s.shortcut_badges).into()),
            ("mask_with_note", if s.mask_with_note { "1" } else { "0" }.into()),
            ("prevent_capture", if s.prevent_capture { "1" } else { "0" }.into()),
            ("card_density", s.card_density.clone()),
            ("window_backdrop", s.window_backdrop.clone()),
            ("renderer_backend", s.renderer_backend.clone()),
        ];
        base.into_iter().chain(s.panel_shortcuts.setting_pairs()).collect()
    }

    pub fn machine_policy_map_from_settings(s: &AppSettings) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for (k, v) in Self::all_setting_pairs(s) {
            if crate::backup::MACHINE_KEYS.contains(&k) {
                map.insert(k.to_owned(), v);
            }
        }
        map
    }

    fn enforce_fail_closed_policy(s: &mut AppSettings) {
        s.run_as_admin = false;
        s.ocr_rapidocr_exe.clear();
        s.ocr_model_dir.clear();
        s.ocr_vision_auto = false;
        if s.secret_policy == "off" {
            s.secret_policy = "skip".into();
        }
    }

    pub fn ensure_db_instance_id(conn: &Connection) -> rusqlite::Result<()> {
        conn.execute(
            "INSERT OR IGNORE INTO settings(key, value)
             SELECT ?1, lower(hex(randomblob(16))) WHERE NOT EXISTS(SELECT 1 FROM settings WHERE key=?1)",
            [crate::secrets::POLICY_DB_INSTANCE_KEY],
        )?;
        Ok(())
    }

    pub fn db_instance_id(conn: &Connection) -> Result<String, String> {
        conn.query_row(
            "SELECT value FROM settings WHERE key=?1",
            [crate::secrets::POLICY_DB_INSTANCE_KEY],
            |r| r.get(0),
        ).map_err(|e| e.to_string())
    }

    pub fn write_policy_anchor(
        conn: &Connection,
        guard: &crate::secrets::MachinePolicyGuard,
    ) -> Result<(), String> {
        if Self::db_instance_id(conn)? != guard.db_instance_id() {
            return Err("数据库实例已变更，已中止写入安全策略".into());
        }
        conn.execute(
            "INSERT INTO settings(key, value) VALUES(?1, ?2), (?3, ?4)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![
                crate::secrets::POLICY_DB_INSTANCE_KEY, guard.db_instance_id(),
                crate::secrets::POLICY_TX_ANCHOR_KEY, guard.tx_id(),
            ],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn read_policy_anchor_from_conn(conn: &Connection) -> crate::secrets::PolicyAnchorState {
        let Some(root) = conn.path().and_then(|p| Path::new(p).parent()) else {
            return crate::secrets::PolicyAnchorState::Unknown;
        };
        match conn.query_row(
            "SELECT (SELECT value FROM settings WHERE key=?1),
                    (SELECT value FROM settings WHERE key=?2)",
            params![crate::secrets::POLICY_DB_INSTANCE_KEY, crate::secrets::POLICY_TX_ANCHOR_KEY],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ) {
            Ok((instance, tx_id)) => crate::secrets::PolicyAnchorState::known(root, instance, tx_id),
            Err(_) => crate::secrets::PolicyAnchorState::Unknown,
        }
    }

    pub fn policy_anchor(&self, conn: &Connection) -> crate::secrets::PolicyAnchorState {
        if self.is_degraded_fallback() {
            crate::secrets::PolicyAnchorState::Unknown
        } else {
            Self::read_policy_anchor_from_conn(conn)
        }
    }

    /// 读取持久化的应用设置（绑定 config_dir 时结合 SQLite 唯一提交锚点前滚/回滚未决事务，并以本机 DPAPI 权威策略覆盖全部 MACHINE_KEYS）
    pub fn load_settings(&self) -> AppSettings {
        let mut s = AppSettings::default();
        let mut anchor_state = crate::secrets::PolicyAnchorState::Unknown;
        // 读锚点与裁决共用连接锁，避免并发保存产生新的预写事务。
        let locked = self.conn.lock().ok();
        if let Some(conn) = locked.as_ref() {
            anchor_state = self.policy_anchor(conn);
            if let Ok(mut stmt) = conn.prepare("SELECT key, value FROM settings WHERE key NOT IN (?1, ?2, ?3)") {
                let internal = [
                    crate::secrets::POLICY_TX_ANCHOR_KEY, crate::secrets::POLICY_DB_INSTANCE_KEY,
                    crate::backup::RELOC_TX_ANCHOR_KEY,
                ];
                if let Ok(rows) = stmt.query_map(internal, |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                }) {
                    for (k, v) in rows.flatten() {
                        Self::apply_setting_kv(&mut s, &k, v);
                    }
                }
            }
        }
        if self.is_policy_untrusted() {
            Self::enforce_fail_closed_policy(&mut s);
        } else if let Some(ref cfg_dir) = self.paths.config_dir {
            match crate::secrets::load_authoritative_machine_policy_with_anchor(cfg_dir, &anchor_state) {
                Ok(crate::secrets::MachinePolicyLoad::Loaded(auth_map)) => {
                    for (def_k, def_v) in Self::machine_policy_map_from_settings(&AppSettings::default()) {
                        Self::apply_setting_kv(&mut s, &def_k, def_v);
                    }
                    for (k, v) in auth_map {
                        if crate::backup::MACHINE_KEYS.contains(&k.as_str()) {
                            Self::apply_setting_kv(&mut s, &k, v);
                        }
                    }
                }
                Ok(crate::secrets::MachinePolicyLoad::NotInitialized) => {}
                Err(_) => {
                    self.policy_untrusted.store(true, Ordering::Release);
                    Self::enforce_fail_closed_policy(&mut s);
                }
            }
        }
        drop(locked);
        crate::shortcuts::sanitize_loaded_shortcuts(
            &mut s.wake_hotkey,
            &mut s.settings_hotkey,
            &mut s.pause_hotkey,
            &mut s.panel_shortcuts,
        );
        s
    }

    /// 保存应用设置到 SQLite 与本机 DPAPI 权威策略：
    /// - 维护/迁移期间、策略文件校验异常（untrusted）期间或离线降级回退期间一律拒绝覆写本机权威策略；
    /// - 采用预写 `.staged.dpapi` + SQLite `__policy_tx_id` 唯一原子提交点协议，SQLite 提交前崩溃自动回滚、提交后崩溃自动前滚。
    pub fn save_settings(&self, s: &AppSettings) -> Result<(), String> {
        if self.pause.is_maintenance_paused() {
            return Err("正在执行数据迁移或备份维护，请稍候再修改设置".into());
        }
        if self.is_policy_untrusted() {
            return Err("本机安全配置文件校验异常，当前处于严格隐私保护模式，已禁止覆写安全策略".into());
        }
        if self.is_degraded_fallback() && self.paths.config_dir.is_some() {
            return Err("当前处于自定义目录离线保护模式，请先恢复磁盘或重新指定存储目录后再修改设置".into());
        }
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let prev_anchor = self.policy_anchor(&conn);
        let policy_guard = if let Some(ref cfg_dir) = self.paths.config_dir {
            let auth_map = Self::machine_policy_map_from_settings(s);
            Some(crate::secrets::save_authoritative_machine_policy_staged(
                cfg_dir,
                &auth_map,
                &prev_anchor,
                &self.data_dir(),
                &Self::db_instance_id(&conn)?,
                Some(self.policy_untrusted.clone()),
            )?)
        } else {
            None
        };
        let pairs = Self::all_setting_pairs(s);
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM settings WHERE key IN ('machine_db_id', 'machine_settings_mac')",
            [],
        )
        .map_err(|e| e.to_string())?;
        for (k, v) in pairs {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )
            .map_err(|e| e.to_string())?;
        }
        if let Some(ref guard) = policy_guard {
            Self::write_policy_anchor(&tx, guard)?;
        }
        if let Err(e) = tx.commit() {
            if let Some(mut guard) = policy_guard {
                if let Err(rb_err) = guard.rollback() {
                    self.policy_untrusted.store(true, Ordering::Release);
                    return Err(format!(
                        "{e}；且回滚安全策略预写日志失败（已暂停自动采集）：{rb_err}"
                    ));
                }
            }
            return Err(e.to_string());
        }
        if let Some(mut guard) = policy_guard {
            guard.commit().map_err(|ce| {
                format!("设置已写入数据库，但安全策略同步未完成（已暂停自动采集）：{ce}")
            })?;
        }
        Ok(())
    }

    /// 将指定记录置顶到最新时间（对应 auto_sort_on_paste）
    pub fn record_item_use(&self, id: i64, touch_updated: bool) -> Result<(), String> {
        self.conn.lock().map_err(|e| e.to_string())?.execute(
            "UPDATE clips SET use_count = use_count + 1, updated_at = CASE WHEN ?2 THEN ?3 ELSE updated_at END WHERE id = ?1 AND deleted_at = 0",
            params![id,touch_updated,Local::now().timestamp_millis()]).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn toggle_top_pin(&self, id: i64) -> Result<bool, String> {
        self.conn.lock().map_err(|e| e.to_string())?.query_row(
            "UPDATE clips SET top_pinned = NOT top_pinned WHERE id = ?1 AND deleted_at = 0 RETURNING top_pinned", [id], |r| r.get(0)).map_err(|e| e.to_string())
    }

    pub fn list_groups(&self) -> Result<Vec<ClipGroup>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare("SELECT g.id,g.name,COUNT(c.id) FROM groups g LEFT JOIN clips c ON c.group_id=g.id AND c.deleted_at=0 GROUP BY g.id ORDER BY g.sort_order,g.id").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| Ok(ClipGroup { id:r.get(0)?,name:r.get(1)?,item_count:r.get(2)? })).map_err(|e| e.to_string())?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())
    }

    pub fn create_group(&self, name: &str) -> Result<i64, String> {
        let name = group_name(name)?;
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute("INSERT INTO groups(name,created_at) VALUES(?1,?2)",params![name,Local::now().timestamp_millis()])
            .map_err(|e| if e.sqlite_error_code()==Some(rusqlite::ErrorCode::ConstraintViolation) { "分组名称已存在".into() } else { e.to_string() })?;
        Ok(conn.last_insert_rowid())
    }

    pub fn rename_group(&self, id: i64, name: &str) -> Result<(), String> {
        let name = group_name(name)?;
        let changed = self.conn.lock().map_err(|e| e.to_string())?.execute("UPDATE groups SET name=?2 WHERE id=?1",params![id,name])
            .map_err(|e| if e.sqlite_error_code()==Some(rusqlite::ErrorCode::ConstraintViolation) { "分组名称已存在".into() } else { e.to_string() })?;
        if changed==0 { return Err("分组不存在".into()); }
        Ok(())
    }

    pub fn delete_group(&self, id: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute("UPDATE clips SET group_id=0 WHERE group_id=?1",[id]).map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM groups WHERE id=?1",[id]).map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn set_item_group(&self, clip_id: i64, group_id: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if group_id != 0 && !conn.query_row("SELECT EXISTS(SELECT 1 FROM groups WHERE id=?1)",[group_id],|r|r.get::<_,bool>(0)).map_err(|e|e.to_string())? {
            return Err("分组不存在".into());
        }
        conn.execute("UPDATE clips SET group_id=?2 WHERE id=?1 AND deleted_at=0",params![clip_id,group_id]).map_err(|e|e.to_string())?;
        Ok(())
    }

    /// 按历史上限与保留天数清理超限未收藏记录（数据迁移与备份维护期间立即跳过，防止并发删改旧库）
    pub fn prune_history(&self, max_count: i32, retention_days: i32) -> Result<(), String> {
        if self.pause.is_maintenance_paused() {
            return Ok(());
        }
        let gen_before = self.generation();
        self.purge_expired_deleted(300_000, 200)?;
        if self.pause.is_maintenance_paused() || self.generation() != gen_before {
            return Ok(());
        }
        let mut files = Vec::new();
        let _files = self.file_gate.lock().map_err(|e| e.to_string())?;
        if self.pause.is_maintenance_paused() || self.generation() != gen_before {
            return Ok(());
        }
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if self.pause.is_maintenance_paused() || self.generation() != gen_before {
            return Ok(());
        }
        {
            let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
            if retention_days > 0 {
                let cutoff = Local::now().timestamp_millis() - (retention_days as i64) * 86_400_000;
                let mut stmt = tx
                    .prepare(
                        "SELECT id, image_path, thumb_path FROM clips
                         WHERE pinned = 0 AND top_pinned = 0 AND deleted_at = 0 AND updated_at < ?1",
                    )
                    .map_err(|e| e.to_string())?;
                let rows: Vec<(i64, String, String)> = stmt
                    .query_map(params![cutoff], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .map_err(|e| e.to_string())?
                    .collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
                for (id, img, thumb) in rows {
                    if !img.is_empty() || !thumb.is_empty() {
                        // 先落入 deleted_at = 1 持久化待擦除队列，文件被占用或中断后下次清理自动重试。
                        tx.execute("UPDATE clips SET deleted_at = 1, ocr_text = '' WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
                        files.push((id, img, thumb));
                    } else {
                        tx.execute("DELETE FROM clips WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
                    }
                }
            }
            if max_count > 0 {
                let mut stmt = tx
                    .prepare(
                        "SELECT id, image_path, thumb_path FROM clips
                         WHERE pinned = 0 AND top_pinned = 0 AND deleted_at = 0
                         ORDER BY updated_at DESC
                         LIMIT -1 OFFSET ?1",
                    )
                    .map_err(|e| e.to_string())?;
                let rows: Vec<(i64, String, String)> = stmt
                    .query_map(params![max_count as i64], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })
                    .map_err(|e| e.to_string())?
                    .collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
                for (id, img, thumb) in rows {
                    if !img.is_empty() || !thumb.is_empty() {
                        tx.execute("UPDATE clips SET deleted_at = 1, ocr_text = '' WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
                        files.push((id, img, thumb));
                    } else {
                        tx.execute("DELETE FROM clips WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
                    }
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
        }
        if files.is_empty() || self.pause.is_maintenance_paused() || self.generation() != gen_before {
            return Ok(());
        }
        let mut refs = ImageReferences::load(&conn, &self.data_dir())?;
        for (id, img, thumb) in files {
            let _ = self.erase_tombstone_with_mode(&conn, &mut refs, id, &img, &thumb, gen_before, false);
        }
        Ok(())
    }

    /// 计算文本/文件列表记录的规范去重哈希（`text:<content>` / `files:<content>`）
    pub fn compute_kind_content_hash(kind: &str, content: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(kind);
        hash.update(b":");
        hash.update(content);
        format!("{:x}", hash.finalize())
    }

    /// 计算十六进制 SHA-256 哈希
    fn sha256_hex(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        let mut s = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    /// 构造精简的卡片预览文本（避免超长文本拖慢 UI 排版）
    fn make_preview(text: &str, max_chars: usize) -> String {
        let trimmed = text.trim();
        let mut out = String::new();
        let mut count = 0usize;
        for ch in trimmed.chars() {
            if count >= max_chars {
                out.push('…');
                break;
            }
            if ch == '\r' {
                continue;
            }
            out.push(ch);
            count += 1;
        }
        out
    }

    fn check_live_capture_generation(&self, expected_generation: Option<u64>) -> Result<(), String> {
        if expected_generation.is_some_and(|expected| {
            self.pause.is_maintenance_paused()
                || self.is_degraded_fallback()
                || self.is_policy_untrusted()
                || self.pause.is_capture_paused()
                || self.generation() != expected
        }) {
            return Err("剪贴板采集跨越了数据库切换或保护状态变更，已丢弃过期快照".into());
        }
        Ok(())
    }

    /// 写入或置顶纯文本记录
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn upsert_text(&self, text: &str, source_app: &str) -> Result<i64, String> {
        self.upsert_text_with_exe(text, source_app, "")
    }
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn upsert_text_with_exe(&self, text: &str, source_app: &str, source_exe: &str) -> Result<i64, String> {
        self.upsert_text_full(text, source_app, source_exe, None, None, false)
    }
    pub fn upsert_text_full(&self, text: &str, source_app: &str, source_exe: &str, html: Option<&[u8]>, rtf: Option<&[u8]>, is_sensitive: bool) -> Result<i64, String> {
        self.upsert_text_full_at_generation(text, source_app, source_exe, html, rtf, is_sensitive, None)?
            .ok_or_else(|| "文本已被静默吸收".into())
    }

    /// 实时采集命中中继回声时返回 None，调用者无需刷新列表或播放提示音。
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_text_full_at_generation(
        &self, text: &str, source_app: &str, source_exe: &str, html: Option<&[u8]>,
        rtf: Option<&[u8]>, is_sensitive: bool, expected_generation: Option<u64>,
    ) -> Result<Option<i64>, String> {
        let hash = Self::compute_kind_content_hash("text", text);
        let now = Local::now().timestamp_millis();
        let html = html.filter(|b| !b.is_empty() && b.len() <= crate::clipboard::RICH_LIMIT);
        let rtf = rtf.filter(|b| !b.is_empty() && b.len() <= crate::clipboard::RICH_LIMIT);
        let flags = i64::from(html.is_some()) | (i64::from(rtf.is_some()) << 1);
        let detected = detect_text_sub_kind(text);
        let sub = if !detected.is_empty() { detected } else if html.is_some() { "html" } else if rtf.is_some() { "rtf" } else { "" };
        let conn = self.conn.lock().map_err(|e|e.to_string())?;
        self.check_live_capture_generation(expected_generation)?;
        if expected_generation.is_some() && relay::absorbs_content(&conn, &hash, source_app, now)? {
            return Ok(None);
        }
        let replace_source = !clipboard::is_clipboard_relay_app(source_app);
        let tx = conn.unchecked_transaction().map_err(|e|e.to_string())?;
        let id = tx.query_row("INSERT INTO clips(kind,content,preview,hash,char_count,source_app,source_exe,created_at,updated_at,sub_kind,rich_flags,is_sensitive)
            VALUES('text',?1,?2,?3,?4,?5,?6,?7,?7,?8,?9,?10)
            ON CONFLICT(hash) DO UPDATE SET updated_at=excluded.updated_at,source_app=CASE WHEN ?11 THEN excluded.source_app ELSE clips.source_app END,
            source_exe=CASE WHEN ?11 AND excluded.source_exe!='' THEN excluded.source_exe ELSE clips.source_exe END,
            deleted_at=0,sub_kind=excluded.sub_kind,rich_flags=excluded.rich_flags,is_sensitive=MAX(clips.is_sensitive,excluded.is_sensitive) RETURNING id",
            params![text,Self::make_preview(text,240),hash,text.chars().count() as i32,
                source_app,source_exe,now,sub,flags,is_sensitive,replace_source], |r|r.get::<_,i64>(0)).map_err(|e|e.to_string())?;
        if flags != 0 {
            tx.execute("INSERT OR REPLACE INTO clip_payloads(clip_id,html_blob,rtf_blob) VALUES(?1,?2,?3)",params![id,html.unwrap_or_default(),rtf.unwrap_or_default()]).map_err(|e|e.to_string())?;
        } else { tx.execute("DELETE FROM clip_payloads WHERE clip_id=?1",[id]).map_err(|e|e.to_string())?; }
        tx.commit().map_err(|e|e.to_string())?;
        Ok(Some(id))
    }
    pub fn get_rich_payload(&self, id: i64) -> Result<(Vec<u8>,Vec<u8>),String> {
        use rusqlite::OptionalExtension;
        self.conn.lock().map_err(|e|e.to_string())?.query_row("SELECT html_blob,rtf_blob FROM clip_payloads WHERE clip_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?)))
            .optional().map(|v|v.unwrap_or_default()).map_err(|e|e.to_string())
    }
    pub fn list_source_apps(&self) -> Result<Vec<(String,usize)>,String> {
        let conn=self.conn.lock().map_err(|e|e.to_string())?;
        let mut stmt=conn.prepare("SELECT source_app,COUNT(*) FROM clips WHERE deleted_at=0 AND source_app!='' GROUP BY source_app ORDER BY COUNT(*) DESC,source_app LIMIT 20").map_err(|e|e.to_string())?;
        let rows=stmt.query_map([],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|e|e.to_string())?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|e|e.to_string())
    }

    /// 写入或置顶文件列表记录
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn upsert_files(&self, paths: &[String], source_app: &str) -> Result<i64, String> {
        self.upsert_files_with_exe(paths, source_app, "")
    }
    pub fn format_files_preview(paths:&[String])->String {
        let mut names=paths.iter().filter(|p|!p.trim().is_empty()).map(|p|Path::new(p).file_name().and_then(|s|s.to_str()).unwrap_or(p));
        let mut preview=names.by_ref().take(4).collect::<Vec<_>>().join("\n");let rest=names.count();if rest>0 {preview.push_str(&format!("\n… 共 {} 个文件",4+rest));}preview
    }
    pub fn upsert_files_with_exe(&self, paths: &[String], source_app: &str, source_exe: &str) -> Result<i64, String> {
        self.upsert_files_with_exe_at_generation(paths, source_app, source_exe, None)?
            .ok_or_else(|| "文件已被静默吸收".into())
    }

    /// 与文本采集一样，None 表示已静默吸收。
    pub fn upsert_files_with_exe_at_generation(
        &self, paths: &[String], source_app: &str, source_exe: &str, expected_generation: Option<u64>,
    ) -> Result<Option<i64>, String> {
        let now = Local::now().timestamp_millis();
        let joined = paths.join("\n");
        let hash = Self::compute_kind_content_hash("files", &joined);

        let preview=Self::format_files_preview(paths);

        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        self.check_live_capture_generation(expected_generation)?;
        if expected_generation.is_some() && relay::absorbs_content(&conn, &hash, source_app, now)? {
            return Ok(None);
        }
        let replace_source = !clipboard::is_clipboard_relay_app(source_app);
        if let Ok(existing_id) =
            conn.query_row("SELECT id FROM clips WHERE hash = ?1", params![hash], |r| {
                r.get::<_, i64>(0)
            })
        {
            conn.execute(
                "UPDATE clips SET updated_at = ?1, source_app = CASE WHEN ?6 THEN ?2 ELSE source_app END, source_exe = CASE WHEN ?6 AND ?4 != '' THEN ?4 ELSE source_exe END, deleted_at = 0, hash_ver = 2, preview = ?5 WHERE id = ?3",
                params![now, source_app, existing_id, source_exe, preview, replace_source],
            )
            .map_err(|e| e.to_string())?;
            return Ok(Some(existing_id));
        }

        conn.execute(
            "INSERT INTO clips (kind, content, preview, hash, char_count, source_app, created_at, updated_at, source_exe, hash_ver)
             VALUES ('files', ?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, 2)",
            params![joined, preview, hash, paths.len() as i32, source_app, now, source_exe],
        )
        .map_err(|e| e.to_string())?;
        Ok(Some(conn.last_insert_rowid()))
    }

    /// 写入或置顶图片记录，返回 (记录ID, 原图路径, 是否为新图片需触发OCR)
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn upsert_image(&self, rgba: &[u8], raw_png: Option<&[u8]>, width: u32, height: u32, source_app: &str) -> Result<(i64, PathBuf, bool), String> {
        self.upsert_image_with_exe(rgba, raw_png, width, height, source_app, "")
    }
    pub fn upsert_image_with_exe(
        &self,
        rgba: &[u8],
        raw_png: Option<&[u8]>,
        width: u32,
        height: u32,
        source_app: &str,
        source_exe: &str,
    ) -> Result<(i64, PathBuf, bool), String> {
        let hash=crate::clipboard::compute_static_rgba_hash(width,height,rgba);
        match self.upsert_image_snapshot(rgba,raw_png.map(|p|(p,"png")),width,height,&hash,source_app,source_exe,crate::clipboard::SourceTrust::Authoritative)? {
            UpsertImageOutcome::Inserted{id,image_path,need_ocr}|UpsertImageOutcome::UpdatedVisible{id,image_path,need_ocr}=>Ok((id,image_path,need_ocr)),
            UpsertImageOutcome::AbsorbedSilent{..}=>Err("敏感截图正在清理".into()),
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_image_snapshot(&self,rgba:&[u8],original:Option<(&[u8],&str)>,width:u32,height:u32,hash:&str, source_app:&str,source_exe:&str,trust:crate::clipboard::SourceTrust)->Result<UpsertImageOutcome,String>{
        self.upsert_image_snapshot_at_generation(
            rgba, original, width, height, hash, source_app, source_exe, trust, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_image_snapshot_at_generation(
        &self, rgba: impl Into<Vec<u8>>, original: Option<(&[u8], &str)>, width: u32, height: u32,
        hash: &str, source_app: &str, source_exe: &str, trust: crate::clipboard::SourceTrust,
        expected_generation: Option<u64>,
    ) -> Result<UpsertImageOutcome, String> {
        let trust = if clipboard::is_clipboard_relay_app(source_app) { SourceTrust::Relay } else { trust };
        let _files=self.file_gate.lock().map_err(|e|e.to_string())?;
        self.check_live_capture_generation(expected_generation)?;
        let now=Local::now().timestamp_millis();
        let mut existing=None;
        let db_instance_id = {
            let conn = self.conn.lock().map_err(|e| e.to_string())?;
            self.check_live_capture_generation(expected_generation)?;
            if let Some((id,path,need_ocr,thumb,previous,updated,deleted,masked))=conn.query_row(
                "SELECT id,image_path,ocr_text='' AND is_sensitive=0,thumb_path,source_app,updated_at,deleted_at,is_sensitive
                 FROM clips WHERE hash=?1", [hash], |r| Ok((
                    r.get::<_,i64>(0)?, r.get::<_,String>(1)?, r.get::<_,bool>(2)?, r.get::<_,String>(3)?,
                    r.get::<_,String>(4)?, r.get::<_,i64>(5)?, r.get::<_,i64>(6)?, r.get::<_,bool>(7)?,
                )),
            ).optional().map_err(migration_error)? {
                if deleted == 1 || (trust != SourceTrust::Authoritative && clipboard::check_clip_writeback(hash).is_some()) {
                    return Ok(UpsertImageOutcome::AbsorbedSilent { id });
                }
                let resolve_local = |raw: &str| {
                    let p = Path::new(raw);
                    if p.is_absolute() { p.to_path_buf() } else { self.data_dir().join(p) }
                };
                let has_original=!path.is_empty() && resolve_local(&path).is_file();
                let intact=has_original && (masked || (!thumb.is_empty() && resolve_local(&thumb).is_file()));
                if has_original && deleted == 0 && trust != SourceTrust::Authoritative
                    && relay::absorbs_echo(&conn,id,updated,now)? {
                    // 用户粘贴时 record_item_use 已按设置排序。回声不能再次改写时间。
                    return Ok(UpsertImageOutcome::AbsorbedSilent { id });
                }
                let replace=!source_app.is_empty() && (trust==SourceTrust::Authoritative || !authoritative(&previous));
                if intact {
                    conn.execute("UPDATE clips SET updated_at=?1,deleted_at=0,hash_ver=2,source_app=CASE WHEN ?2 THEN ?3 ELSE source_app END,source_exe=CASE WHEN ?2 AND (?4!='' OR source_app!=?3 COLLATE NOCASE) THEN ?4 ELSE source_exe END WHERE id=?5",params![now,replace,source_app,source_exe,id]).map_err(|e|e.to_string())?;
                    return Ok(UpsertImageOutcome::UpdatedVisible{id,image_path:path.into(),need_ocr});
                }
                existing = Some((id, need_ocr, replace, masked));
            }
            Self::ensure_db_instance_id(&conn).map_err(migration_error)?;
            Self::db_instance_id(&conn)?
        };

        // 两份内容均编码完成后再落盘，缩短敏感图片未关联数据库的时间。
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_raw(width, height, rgba.into())
                .ok_or_else(|| "构造 RGBA 图像缓冲区失败".to_string())?;
        if existing.is_none() && original.is_none_or(|(bytes, _)| clipboard::detect_animated_format(bytes).is_none()) {
            if let Some((item, image_path)) = self.near_relay_image(&img, trust, now)? {
                let conn = self.conn.lock().map_err(migration_error)?;
                self.check_live_capture_generation(expected_generation)?;
                let id = item.id;
                if trust != SourceTrust::Authoritative {
                    return Ok(UpsertImageOutcome::AbsorbedSilent { id });
                }
                let updated = conn.execute(
                    "UPDATE clips SET updated_at=?1,source_app=?2,source_exe=?3
                     WHERE id=?4 AND deleted_at=0 AND hash=?5",
                    params![now,source_app,source_exe,id,item.hash],
                ).map_err(migration_error)?;
                if updated == 1 {
                    let need_ocr = !item.is_sensitive && item.ocr_text.is_empty();
                    return Ok(UpsertImageOutcome::UpdatedVisible { id, image_path, need_ocr });
                }
            }
        }
        let dyn_img = image::DynamicImage::ImageRgba8(img);

        let (orig_bytes, ext) = match original {
            Some((bytes, ext)) => (std::borrow::Cow::Borrowed(bytes), ext),
            None => (std::borrow::Cow::Owned(crate::backup::encode_png_bytes(&dyn_img)?), "png"),
        };
        let thumb_bytes = if existing.is_some_and(|(_, _, _, masked)| masked) {
            None
        } else {
            Some(crate::backup::encode_png_bytes(&scaled_thumbnail(dyn_img))?)
        };
        self.check_live_capture_generation(expected_generation)?;
        let mut staged = StagedImageFilesGuard {
            data_dir: self.data_dir(),
            db_instance_id,
            stage_names: Vec::new(),
            files: Vec::new(),
            committed: false,
        };
        let image_path = staged.stage(&format!("{hash}.{ext}"), &orig_bytes, |path| {
            // 静态图允许 PNG 编码差异，动画必须逐字节一致。
            clipboard::detect_animated_format(&orig_bytes).is_none()
                && matches!(decode_file(path), Some(ClipboardSnapshot::Image {
                    hash: disk_hash, width: w, height: h, is_animated: false, ..
                }) if disk_hash == hash && w == width && h == height)
        })?;
        #[cfg(test)]
        tests::interrupt_image_stage(self, 1);
        self.check_live_capture_generation(expected_generation)?;
        let thumb_str = match thumb_bytes {
            Some(bytes) => staged.stage(&format!("{hash}_thumb.png"), &bytes, |_| false)?
                .to_string_lossy().into_owned(),
            None => String::new(),
        };
        #[cfg(test)]
        tests::interrupt_image_stage(self, 2);

        let img_str = image_path.to_string_lossy().to_string();
        let preview = format!("图片 {width} × {height}");

        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        self.check_live_capture_generation(expected_generation)?;
        if let Some((id, needs_ocr, replace, _)) = existing {
            let updated = conn.execute(
                "UPDATE clips SET content=?1,image_path=?1,thumb_path=CASE WHEN is_sensitive=0 THEN ?2 ELSE thumb_path END,
                    updated_at=?3,deleted_at=0,hash_ver=2,
                    source_app=CASE WHEN ?4 THEN ?5 ELSE source_app END,
                    source_exe=CASE WHEN ?4 AND (?6!='' OR source_app!=?5 COLLATE NOCASE) THEN ?6 ELSE source_exe END
                 WHERE id=?7 AND hash=?8 AND deleted_at != 1",
                params![img_str, thumb_str, now, replace, source_app, source_exe, id, hash],
            ).map_err(|e| e.to_string())?;
            if updated != 1 {
                return Err("待修复图片记录已变更，已取消写入".into());
            }
            staged.commit();
            return Ok(UpsertImageOutcome::UpdatedVisible{id,image_path,need_ocr:needs_ocr});
        }
        let inserted = conn.execute(
            "INSERT INTO clips (kind, content, preview, hash, image_path, thumb_path, width, height, source_app, created_at, updated_at, source_exe, hash_ver)
             VALUES ('image', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10, 2)",
            params![
                img_str,
                preview,
                hash,
                img_str,
                thumb_str,
                width as i32,
                height as i32,
                source_app,
                now,
                source_exe
            ],
        )
        .map_err(|e| e.to_string())?;

        if inserted != 1 {
            return Err("图片记录未写入，已取消保存".into());
        }
        staged.commit();
        Ok(UpsertImageOutcome::Inserted{id:conn.last_insert_rowid(),image_path,need_ocr:true})
    }

    /// 后台 OCR 完成后回写识别文本，支持“以文搜图”
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn update_ocr_text(&self, id: i64, text: &str) -> Result<(), String> {
        self.write_ocr(id, text, self.generation(), false, true)
    }

    /// 持久化 OCR 识别结果；当策略为 `skip` 且自动 OCR 在未收藏/未备注的新截图中检出敏感凭据时，彻底移除该记录及托管图片文件并返回 `Ok(true)`。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn store_ocr_result(&self, id: i64, text: &mut String, generation: u64, policy: &str, manual: bool) -> Result<bool, String> {
        let sensitive = policy != "off" && crate::secrets::contains_secret(text);
        self.store_ocr_result_classified(id, text, generation, policy, manual, sensitive)
    }

    pub fn store_ocr_result_classified(&self, id: i64, text: &mut String, generation: u64, policy: &str, manual: bool, sensitive: bool) -> Result<bool, String> {
        if sensitive && policy == "skip" {
            let _files = self.file_gate.lock().map_err(migration_error)?;
            let conn = self.conn.lock().map_err(|e| e.to_string())?;
            if self.generation() != generation || self.pause.is_maintenance_paused() {
                return Err("旧数据目录的 OCR 任务已取消".into());
            }
            let row: Option<(String, String, bool, bool)> = conn.query_row(
                "SELECT image_path, thumb_path, pinned != 0 OR top_pinned != 0 OR trim(note) != '' OR group_id != 0,
                 is_sensitive FROM clips WHERE id = ?1 AND deleted_at != 1 AND kind = 'image'",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            ).optional().map_err(migration_error)?;
            let tombstone_paths = match row {
                // 在途的自动 OCR 不得删除后来由用户主动遮罩的截图。
                Some((_, _, _, true)) if !manual => return Ok(false),
                Some((img, thumb, false, _)) if !manual => {
                    // 先打上不可撤销墓碑（deleted_at=1）并清空识别正文，确保界面瞬间隐藏且即使物理删除失败仍留在重试清理队列
                    conn.execute(
                        "UPDATE clips SET ocr_text = '', is_sensitive = 1, deleted_at = 1 WHERE id = ?1",
                        [id],
                    ).map_err(migration_error)?;
                    Some((img, thumb))
                }
                Some(_) => {
                    conn.execute(
                        "UPDATE clips SET ocr_text = '', is_sensitive = 1 WHERE id = ?1 AND deleted_at != 1",
                        [id],
                    ).map_err(migration_error)?;
                    self.clear_masked_thumbnails(&conn, Some(id), Some(generation))?;
                    None
                }
                None => {
                    text.clear();
                    return Ok(false);
                }
            };
            if let Some((img, thumb)) = tombstone_paths {
                text.clear();
                let mut refs = ImageReferences::load(&conn, &self.data_dir())?;
                return match self.erase_tombstone(&conn, &mut refs, id, &img, &thumb, generation) {
                    Ok(()) => Ok(true),
                    Err(e) => Err(format!("敏感截图已隐藏并排入重试清理队列：{e}")),
                };
            }
            return Ok(false);
        }
        self.write_ocr(id, text, generation, sensitive, manual)?;
        Ok(false)
    }

    fn write_ocr(&self, id: i64, ocr_text: &str, generation: u64, mark_sensitive: bool, manual: bool) -> Result<(), String> {
        let _files = self.file_gate.lock().map_err(migration_error)?;
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if self.generation() != generation || self.pause.is_maintenance_paused() {
            return Err("旧数据目录的 OCR 任务已取消".into());
        }
        let changed = conn.execute(
            "UPDATE clips SET ocr_text = ?1, is_sensitive = CASE WHEN ?3 THEN 1 ELSE is_sensitive END
             WHERE id = ?2 AND deleted_at != 1 AND (?4 OR is_sensitive = 0)",
            params![ocr_text.trim(), id, mark_sensitive, manual],
        ).map_err(migration_error)?;
        if mark_sensitive && changed != 0 {
            self.clear_masked_thumbnails(&conn, Some(id), Some(generation))?;
        }
        Ok(())
    }

    /// 按范围（全部/收藏）、类型（不限/文本/图片/文件）与关键词叠加查询，同时返回当前筛选结果总数
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn query(
        &self,
        range: &str,
        category: &str,
        keyword: &str,
        limit: usize,
    ) -> Result<(Vec<ClipItem>, usize), String> {
        self.query_filtered(range, category, 0, "updated", "", keyword, limit)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn query_filtered(&self, range: &str, category: &str, group_id: i64, sort_mode: &str, source_app: &str, keyword: &str, limit: usize) -> Result<(Vec<ClipItem>, usize), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let kw = keyword.trim();
        let mut conditions = vec!["deleted_at = 0".to_string()];
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if matches!(range, "favorite" | "pinned") {
            conditions.push("pinned = 1".to_string());
        }
        if matches!(category, "text" | "image" | "files") {
            values.push(category.to_string().into());
            conditions.push(format!("kind = ?{}", values.len()));
        }
        if group_id > 0 {
            values.push(group_id.into());
            conditions.push(format!("group_id = ?{}", values.len()));
        }
        if !source_app.is_empty() { values.push(source_app.to_string().into()); conditions.push(format!("source_app = ?{}",values.len())); }
        let order = match sort_mode {
            "created" => "top_pinned DESC, clips.created_at DESC, clips.id DESC",
            "use_count" => "top_pinned DESC, use_count DESC, updated_at DESC, clips.id DESC",
            _ => "top_pinned DESC, updated_at DESC, clips.id DESC",
        };
        let mut match_column = "''".to_string();
        if !kw.is_empty() {
            values.push(kw.to_owned().into());
            let n = values.len();
            match_column = format!("match_window_icase(content, ocr_text, note, ?{n})");
            conditions.push(format!("(contains_icase(source_app, ?{n}) OR contains_icase(note, ?{n}) OR contains_icase(content, ?{n}) OR contains_ocr_icase(ocr_text, ?{n}))"));
            if kw.chars().count() >= 3 && !kw.contains('\0') {
                // 双引号转义为 FTS 短语，所有符号都按字面值处理。
                values.push(format!("\"{}\"", kw.replace('"', "\"\"")).into());
                let indexed = format!("clips.id IN (SELECT rowid FROM clips_fts WHERE clips_fts MATCH ?{})", values.len());
                conditions.push(if kw.chars().any(is_cjk_script) {
                    format!("({indexed} OR (kind='image' AND ocr_text!='' AND contains_ocr_icase(ocr_text, ?{n})))")
                } else { indexed });
            }
        }
        let filter = if conditions.is_empty() { String::new() } else { format!(" WHERE {}", conditions.join(" AND ")) };
        let filtered_count: usize = conn.prepare_cached(&format!("SELECT COUNT(*) FROM clips{filter}"))
            .map_err(migration_error)?.query_row(rusqlite::params_from_iter(values.iter()), |r| r.get(0)).map_err(|e| e.to_string())?;
        values.push((limit as i64).into());
        let sql = format!(
            "SELECT clips.id, kind,
             CASE WHEN kind = 'files' OR sub_kind = 'path' THEN substr(content, 1, 32768)
                  WHEN kind = 'text' AND char_count <= 64 THEN substr(content, 1, 64) ELSE '' END,
             preview, substr(ocr_text, 1, 240), image_path, thumb_path, width, height, char_count, source_app, pinned, updated_at, {match_column}, sub_kind, note, source_exe, top_pinned, group_id, COALESCE(g.name,''), use_count, rich_flags, is_sensitive, clips.hash, clips.hash_ver
             FROM clips LEFT JOIN groups g ON g.id=clips.group_id{filter} ORDER BY {order} LIMIT ?{}", values.len());
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(
                rusqlite::params_from_iter(values.iter()),
                |r| {
                    Ok(ClipItem {
                        hash:r.get(23)?, hash_ver: r.get(24)?, rich_flags: r.get(21)?, is_sensitive: r.get(22)?,
                        top_pinned: r.get(17)?, group_id: r.get(18)?, group_name: r.get(19)?, use_count: r.get(20)?,
                        match_source: r.get(13)?,
                        sub_kind: r.get(14)?, note: r.get(15)?, source_exe: r.get(16)?,
                        id: r.get(0)?,
                        kind: r.get(1)?,
                        content: r.get(2)?,
                        preview: r.get(3)?,
                        ocr_text: r.get(4)?,
                        image_path: r.get(5)?,
                        thumb_path: r.get(6)?,
                        width: r.get(7)?,
                        height: r.get(8)?,
                        char_count: r.get(9)?,
                        source_app: r.get(10)?,
                        pinned: r.get::<_, i64>(11)? != 0,
                        updated_at: r.get(12)?,
                    })
                },
            )
            .map_err(|e| e.to_string())?;

        let mut items = Vec::new();
        for row in rows {
            items.push(row.map_err(|e| e.to_string())?);
        }
        Ok((items, filtered_count))
    }

    /// 按 ID 获取单条记录
    pub fn get_by_id(&self, id: i64) -> Result<Option<ClipItem>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, kind, content, preview, ocr_text, image_path, thumb_path, width, height, char_count, source_app, pinned, updated_at, sub_kind, note, source_exe, top_pinned, group_id, COALESCE((SELECT name FROM groups WHERE groups.id = clips.group_id),''), use_count, rich_flags, is_sensitive, hash, hash_ver
                 FROM clips WHERE id = ?1 AND deleted_at = 0",
            )
            .map_err(|e| e.to_string())?;

        let mut rows = stmt
            .query_map(params![id], |r| {
                Ok(ClipItem {
                    hash:r.get(22)?, hash_ver: r.get(23)?, rich_flags: r.get(20)?, is_sensitive: r.get(21)?,
                    top_pinned: r.get(16)?, group_id: r.get(17)?, group_name: r.get(18)?, use_count: r.get(19)?,
                    match_source: String::new(),
                    sub_kind: r.get(13)?, note: r.get(14)?, source_exe: r.get(15)?,
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    content: r.get(2)?,
                    preview: r.get(3)?,
                    ocr_text: r.get(4)?,
                    image_path: r.get(5)?,
                    thumb_path: r.get(6)?,
                    width: r.get(7)?,
                    height: r.get(8)?,
                    char_count: r.get(9)?,
                    source_app: r.get(10)?,
                    pinned: r.get::<_, i64>(11)? != 0,
                    updated_at: r.get(12)?,
                })
            })
            .map_err(|e| e.to_string())?;

        Ok(rows.next().and_then(Result::ok))
    }

    pub fn set_item_sensitive(&self, id: i64, sensitive: bool) -> Result<(), String> {
        self.set_item_sensitive_at_generation(id, sensitive, self.generation())
    }

    pub fn set_item_sensitive_at_generation(&self, id: i64, sensitive: bool, generation: u64) -> Result<(), String> {
        let _files = self.file_gate.lock().map_err(migration_error)?;
        let conn = self.conn.lock().map_err(migration_error)?;
        if self.generation() != generation || self.pause.is_maintenance_paused() {
            return Err("数据目录正在维护或已切换，请重试".into());
        }
        // 先提交遮罩，缓存被占用时也不能回退为明文。
        let has_thumb: bool = conn.query_row(
            "UPDATE clips SET is_sensitive=?1 WHERE id=?2 AND deleted_at=0 RETURNING thumb_path!=''",
            params![sensitive, id], |row| row.get(0),
        ).optional().map_err(migration_error)?.ok_or("记录已不存在")?;
        if sensitive && has_thumb {
            self.clear_masked_thumbnails(&conn, Some(id), Some(generation))?;
        }
        Ok(())
    }

    // 仅供初次打开或持锁恢复后的维护阶段使用，缓存占用不能阻止打开数据。
    pub(crate) fn retry_masked_thumbnail_cleanup(&self, conn: &Connection) {
        if self.clear_masked_thumbnails(conn, None, None).is_err() {
            crate::diagnostics::event("storage", "cleanup", "busy", 1);
        }
    }

    // 持有 file_gate 和 conn。先解除缩略图引用，再检查原图和其它记录的引用。
    // 文件占用时只回滚缓存路径，重启可据此重试；不可撤销墓碑交由专用清理流程处理。
    fn clear_masked_thumbnails(&self, conn: &Connection, id: Option<i64>, generation: Option<u64>) -> Result<(), String> {
        let tx = conn.unchecked_transaction().map_err(migration_error)?;
        let thumbs = {
            let sql = if id.is_some() {
                "SELECT id,thumb_path FROM clips WHERE id=?1 AND is_sensitive!=0 AND deleted_at!=1 AND thumb_path!=''"
            } else {
                "SELECT id,thumb_path FROM clips WHERE ?1 IS NULL AND is_sensitive!=0 AND deleted_at!=1 AND thumb_path!=''"
            };
            let mut stmt = tx.prepare(sql).map_err(migration_error)?;
            let rows = stmt.query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                .map_err(migration_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(migration_error)?
        };
        if thumbs.is_empty() { return Ok(()); }
        for (clip, _) in &thumbs {
            tx.execute("UPDATE clips SET thumb_path='' WHERE id=?1", [clip]).map_err(migration_error)?;
        }
        let refs = ImageReferences::load(&tx, &self.data_dir())?;
        for (_, path) in thumbs {
            if path.to_ascii_lowercase().ends_with("_thumb.png") {
                self.remove_managed_file_checked(&path, None, generation, &refs)
                    .map_err(|e| format!("已遮罩，缩略图清理失败，重启后重试：{e}"))?;
            }
        }
        tx.commit().map_err(migration_error)
    }

    /// 切换收藏状态
    pub fn toggle_pin(&self, id: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE clips SET pinned = CASE WHEN pinned = 0 THEN 1 ELSE 0 END WHERE id = ?1 AND deleted_at = 0",
            params![id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 删除单条记录并清理磁盘关联图片
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn delete(&self, id: i64) -> Result<(), String> {
        let paths: Option<(String, String)> = {
            let conn = self.conn.lock().map_err(|e| e.to_string())?;
            let p = conn
                .query_row(
                    "SELECT image_path, thumb_path FROM clips WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .ok();
            conn.execute("DELETE FROM clips WHERE id = ?1", params![id])
                .map_err(|e| e.to_string())?;
            p
        };

        if let Some((img, thumb)) = paths {
            self.remove_managed_file(&img);
            self.remove_managed_file(&thumb);
        }
        Ok(())
    }

    /// 仅删除位于 LitePaste 自身缓存目录下的文件，防止误删从 EcoPaste 引用过来的原图
    fn remove_managed_file(&self, path_str: &str) {
        let Ok(_files) = self.file_gate.lock() else { return };
        let Ok(conn) = self.conn.lock() else { return };
        if let Ok(refs) = ImageReferences::load(&conn, &self.data_dir()) {
            let _ = self.remove_managed_file_checked(path_str, None, None, &refs);
        }
    }

    fn erase_tombstone(&self, conn: &Connection, refs: &mut ImageReferences, id: i64,
        img: &str, thumb: &str, generation: u64) -> Result<(), String> {
        self.erase_tombstone_with_mode(conn, refs, id, img, thumb, generation, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn erase_tombstone_with_mode(&self, conn: &Connection, refs: &mut ImageReferences, id: i64,
        img: &str, thumb: &str, generation: u64, strict_tombstone: bool) -> Result<(), String> {
        let identity = "id=?1 AND deleted_at=1 AND image_path=?2 AND thumb_path=?3";
        let current: bool = conn.query_row(&format!("SELECT EXISTS(SELECT 1 FROM clips WHERE {identity})"),
            params![id, img, thumb], |r| r.get(0)).map_err(migration_error)?;
        if !current { return Err("待擦除墓碑记录状态已变更".into()); }
        for path in [img, thumb] {
            self.remove_managed_file_checked_mode(path, Some(id), Some(generation), refs, strict_tombstone)?;
        }
        if self.generation() != generation || self.pause.is_maintenance_paused() {
            return Err("数据目录正在维护或代际已切换".into());
        }
        conn.execute(&format!("DELETE FROM clips WHERE {identity}"), params![id, img, thumb]).map_err(migration_error)?;
        for path in [img, thumb] {
            if !path.is_empty() {
                if let Some(ids) = refs.0.get_mut(&crate::fs_guard::normalize_local_key(&self.data_dir().join(path))) {
                    ids.remove(&id);
                }
            }
        }
        Ok(())
    }

    fn remove_managed_file_checked(&self, path_str: &str, exclude_id: Option<i64>,
        expected_gen: Option<u64>, refs: &ImageReferences) -> Result<(), String> {
        self.remove_managed_file_checked_mode(path_str, exclude_id, expected_gen, refs, true)
    }

    fn remove_managed_file_checked_mode(&self, path_str: &str, exclude_id: Option<i64>,
        expected_gen: Option<u64>, refs: &ImageReferences, strict_tombstone: bool) -> Result<(), String> {
        if let Some(gen) = expected_gen {
            if self.pause.is_maintenance_paused() || self.generation() != gen {
                return Err("数据目录正在维护或代际已切换".into());
            }
        }
        self.remove_managed_file_locked_mode(path_str, exclude_id, expected_gen, refs, strict_tombstone)
    }

    /// 在调用方已持有 `self.file_gate` 的前提下安全删除受管图片文件：
    /// - 强制要求目标文件无重解析点、位于 `data_dir/images` 直接子级且文件名满足 `is_managed_image_filename`，绝不删除 `images/family.jpg` 等个人文件；
    /// - 在同一把 `file_gate` + `conn` 锁内二次核对目录代际与 `deleted_at = 1` 墓碑身份，消除跨越备份恢复/迁移的删图竞争窗口。
    fn remove_managed_file_locked(
        &self,
        path_str: &str,
        exclude_id: Option<i64>,
        expected_gen: Option<u64>,
        refs: &ImageReferences,
    ) -> Result<(), String> {
        self.remove_managed_file_locked_mode(path_str, exclude_id, expected_gen, refs, true)
    }

    fn remove_managed_file_locked_mode(
        &self,
        path_str: &str,
        exclude_id: Option<i64>,
        expected_gen: Option<u64>,
        refs: &ImageReferences,
        strict_tombstone: bool,
    ) -> Result<(), String> {
        use std::path::Component;
        if path_str.is_empty() {
            return Ok(());
        }
        if let Some(gen) = expected_gen {
            if self.pause.is_maintenance_paused() || self.generation() != gen {
                return Err("数据目录正在维护或代际已切换".into());
            }
        }
        let raw_path = Path::new(path_str);
        if crate::fs_guard::is_unc_like(raw_path)
            || raw_path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return if exclude_id.is_some() && strict_tombstone {
                crate::diagnostics::event("storage", "tombstone_untrusted", "traversal", 1);
                Err("待擦除墓碑路径包含 UNC 或越界组件，已拒绝物理删除".into())
            } else {
                Ok(())
            };
        }
        let root = self.data_dir();
        let images_dir = root.join("images");
        if crate::fs_guard::is_reparse_or_symlink(&images_dir)? {
            return Err("受管图片目录包含符号链接或重解析点".into());
        }
        let candidate = root.join(raw_path);
        if crate::fs_guard::is_reparse_or_symlink(&candidate)? {
            return Err("待删除图片路径包含符号链接或重解析点".into());
        }
        let Some(raw_fname) = candidate.file_name().and_then(|name| name.to_str()) else {
            return if exclude_id.is_some() && strict_tombstone {
                Err("待擦除墓碑文件名无效".into())
            } else {
                Ok(())
            };
        };
        let valid_managed_name = crate::fs_guard::is_managed_image_filename(raw_fname);
        match candidate.try_exists() {
            Ok(false) => {
                if !valid_managed_name && exclude_id.is_some() && strict_tombstone {
                    crate::diagnostics::event("storage", "tombstone_untrusted", "non_managed", 1);
                    return Err("待擦除墓碑指向非受管命名文件，已保留记录以供排查".into());
                }
                return Ok(());
            }
            Err(e) => return Err(format!("无法确认受管图片状态: {e}")),
            Ok(true) => {}
        }
        if !valid_managed_name
            || !crate::fs_guard::is_strict_managed_child_file(&candidate, &images_dir, true)
        {
            return if exclude_id.is_some() && strict_tombstone {
                crate::diagnostics::event("storage", "tombstone_untrusted", "blocked", 1);
                Err("待擦除墓碑指向非受管图片文件，已拒绝物理删除以保护本地文件".into())
            } else {
                Ok(())
            };
        }
        let path = candidate
            .canonicalize()
            .map_err(|e| format!("无法解析受管图片路径: {e}"))?;
        if refs.0.get(&crate::fs_guard::normalize_local_key(&path))
            .is_some_and(|ids| ids.iter().any(|id| Some(*id) != exclude_id)) {
            return Ok(());
        }
        for attempt in 0..4 {
            if expected_gen.is_some_and(|gen| self.generation() != gen || self.pause.is_maintenance_paused()) {
                return Err("数据目录正在维护或代际已切换".into());
            }
            if crate::fs_guard::is_reparse_or_symlink(&candidate)? {
                return Err("待删除图片被替换为重解析点，已中止删除".into());
            }
            let _ = fs::remove_file(&candidate);
            if matches!(candidate.try_exists(), Ok(false)) {
                return Ok(());
            }
            if attempt < 3 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        match candidate.try_exists() {
            Ok(false) => Ok(()),
            _ => Err("受管图片文件正被占用或无法确认删除状态".into()),
        }
    }

    /// 提取单张图片文件记录对应的受信任磁盘路径：
    /// - `kind == "image"` 仅信任当前受管 `images/` 目录下的规范文件或合法的 EcoPaste 导入资源目录，彻底拦截外部数据库指向任意宿主隐私图片；
    /// - `kind == "files"` 拒绝外部归档/跨目录导入的 `hash_ver = 1 | 3` 记录，并统一使用 `is_unc_like` 放行本机长路径 `\\?\D:\...` 同时拦截一切 UNC 路径。
    pub fn resolve_image_source_path(&self, item: &ClipItem) -> Option<PathBuf> {
        use std::os::windows::fs::MetadataExt;
        use std::path::Component;
        if item.kind == "image" && !item.image_path.is_empty() {
            let raw = Path::new(&item.image_path);
            if crate::fs_guard::is_unc_like(raw)
                || raw.components().any(|c| matches!(c, Component::ParentDir))
            {
                return None;
            }
            let p = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                self.data_dir().join(raw)
            };
            let managed_images = self.data_dir().join("images");
            if crate::fs_guard::is_strict_managed_child_file(&p, &managed_images, true)
                || crate::backup::is_trusted_ecopaste_asset_path(&p, self.paths.config_dir.as_deref(), true)
            {
                return Some(p);
            }
        } else if item.kind == "files" && !matches!(item.hash_ver, 1 | 3) {
            let mut lines = item.content.lines().filter(|l| !l.trim().is_empty());
            if let (Some(first), None) = (lines.next(), lines.next()) {
                let first = first.trim();
                let p = PathBuf::from(first);
                if !p.is_absolute() || crate::fs_guard::is_unc_like(&p)
                    || p.components().any(|c| matches!(c, Component::ParentDir))
                {
                    return None;
                }
                if crate::clipboard::is_image_file_path(first) {
                    let regular = fs::symlink_metadata(&p).is_ok_and(|m| {
                        m.is_file()
                            && !m.file_type().is_symlink()
                            && (m.file_attributes() & 0x0400) == 0
                    });
                    if regular {
                        return Some(p);
                    }
                }
            }
        }
        None
    }

    // 只校验图片身份，不重复取出可能含有敏感信息的 OCR 和备注。
    fn check_thumb_source(conn: &Connection, item: &ClipItem) -> Option<()> {
        conn.query_row(
            "SELECT 1 FROM clips WHERE id=?1 AND deleted_at=0 AND kind=?2 AND is_sensitive=?3
             AND hash=?4 AND hash_ver=?5 AND image_path=?6 AND (kind='image' OR content=?7)",
            params![item.id, item.kind, item.is_sensitive, item.hash, item.hash_ver, item.image_path, item.content],
            |_| Ok(()),
        ).ok()
    }

    /// 仅供用户主动揭示一条记录时调用。直接从受信原图生成内存缩略图，不接触磁盘缓存。
    pub fn reveal_thumb_at_generation(&self, item: &ClipItem, generation: u64) -> Option<image::RgbaImage> {
        let check = || {
            let _files = self.file_gate.lock().ok()?;
            if self.pause.is_maintenance_paused() || self.generation() != generation { return None; }
            let conn = self.conn.lock().ok()?;
            Self::check_thumb_source(&conn, item)
        };
        check()?;
        let path = self.resolve_image_source_path(item)?;
        let thumb = scaled_thumbnail(decode_image_bounded(&path)?).into_rgba8();
        check()?;
        Some(thumb)
    }

    /// 按需为缺少缩略图的图片记录（含 EcoPaste 旧图及单张图片文件记录）懒生成缩略图并缓存路径
    #[cfg(test)]
    pub fn ensure_thumb_for_item(&self, item: &ClipItem) -> Option<PathBuf> {
        self.ensure_thumb_at_generation(item, self.generation())
    }

    pub fn ensure_thumb_at_generation(&self, item: &ClipItem, generation: u64) -> Option<PathBuf> {
        let files = self.file_gate.lock().ok()?;
        if item.is_sensitive || self.generation() != generation || self.pause.is_maintenance_paused() { return None; }
        let current = self.get_by_id(item.id).ok()??;
        if !thumb_content_matches(item, &current) { return None; }
        let root = self.data_dir();
        let managed_images = root.join("images");
        if !current.thumb_path.is_empty() {
            let raw = Path::new(&current.thumb_path);
            let p = if raw.is_absolute() { raw.to_path_buf() } else { root.join(raw) };
            if crate::fs_guard::is_strict_managed_child_file(&p, &managed_images, true) {
                return Some(p);
            }
        }
        // 外部图片解码不持有 file_gate，避免慢磁盘或大图阻塞采集与敏感擦除。
        drop(files);
        let src = self.resolve_image_source_path(&current)?;
        let thumb = scaled_thumbnail(decode_image_bounded(&src)?);
        self.cache_thumbnail(&current, generation, &src, &thumb)
    }

    fn cache_thumbnail(&self, current: &ClipItem, generation: u64, src: &Path, thumb: &image::DynamicImage) -> Option<PathBuf> {
        let _files = self.file_gate.lock().ok()?;
        if current.is_sensitive || self.generation() != generation || self.pause.is_maintenance_paused() { return None; }
        let conn = self.conn.lock().ok()?;
        // 解码期间用户可能点了遮罩。核对当前行后再写入，直至更新完成均持有同一把文件锁。
        Self::check_thumb_source(&conn, current)?;
        let hash = Self::sha256_hex(src.to_string_lossy().as_bytes());
        let thumb_fname = format!("th_{hash}_thumb.png");
        let managed_images = self.data_dir().join("images");
        let thumb_path = crate::backup::encode_png_to_managed_asset(
            &managed_images,
            &thumb_fname,
            true,
            thumb,
        )
        .ok()?;
        let thumb_str = thumb_path.to_string_lossy().to_string();
        conn.execute(
            "UPDATE clips SET thumb_path=?1 WHERE id=?2 AND deleted_at=0 AND is_sensitive=0",
            params![thumb_str, current.id],
        ).ok()?;
        Some(thumb_path)
    }

    /// 清空所有未收藏记录并清理对应图片
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn clear_unpinned(&self) -> Result<(), String> {
        let paths: Vec<(String, String)> = {
            let conn = self.conn.lock().map_err(|e| e.to_string())?;
            let mut stmt = conn
                .prepare("SELECT image_path, thumb_path FROM clips WHERE pinned = 0 AND top_pinned = 0 AND (image_path != '' OR thumb_path != '')")
                .map_err(|e| e.to_string())?;
            let list: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| e.to_string())?
                .flatten()
                .collect();
            conn.execute("DELETE FROM clips WHERE pinned = 0 AND top_pinned = 0", [])
                .map_err(|e| e.to_string())?;
            list
        };

        for (img, thumb) in paths {
            self.remove_managed_file(&img);
            self.remove_managed_file(&thumb);
        }
        Ok(())
    }

    /// 统计总记录数
    #[allow(dead_code)]
    pub fn total_count(&self) -> usize {
        self.conn
            .lock()
            .ok()
            .and_then(|c| c.query_row("SELECT COUNT(*) FROM clips WHERE deleted_at = 0", [], |r| r.get::<_, i64>(0)).ok())
            .unwrap_or(0) as usize
    }

    pub fn update_note(&self, id: i64, note: &str) -> Result<(), String> {
        self.conn.lock().map_err(|e| e.to_string())?.execute("UPDATE clips SET note = ?1, pinned = CASE WHEN ?1 != '' AND (SELECT value FROM settings WHERE key='auto_favorite_on_note')='1' THEN 1 ELSE pinned END WHERE id = ?2 AND deleted_at = 0", params![note.trim(),id]).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn soft_delete(&self, id: i64) -> Result<bool, String> {
        self.conn.lock().map_err(|e| e.to_string())?.execute("UPDATE clips SET deleted_at = ?1 WHERE id = ?2 AND deleted_at = 0", params![next_delete_batch_token(),id]).map(|n| n > 0).map_err(|e| e.to_string())
    }

    pub fn soft_clear_unpinned(&self) -> Result<usize, String> {
        self.conn.lock().map_err(|e| e.to_string())?.execute("UPDATE clips SET deleted_at = ?1 WHERE pinned = 0 AND top_pinned = 0 AND deleted_at = 0", params![next_delete_batch_token()]).map_err(|e| e.to_string())
    }

    pub fn count_unpinned_active(&self) -> usize {
        self.conn.lock().ok().and_then(|c| c.query_row("SELECT COUNT(*) FROM clips WHERE pinned = 0 AND top_pinned = 0 AND deleted_at = 0", [], |r| r.get(0)).ok()).unwrap_or(0)
    }

    pub fn can_undo_delete(&self) -> bool {
        self.conn.lock().ok().and_then(|c| c.query_row("SELECT EXISTS(SELECT 1 FROM clips WHERE deleted_at > ?1)", [Local::now().timestamp_millis()-300_000], |r| r.get(0)).ok()).unwrap_or(false)
    }

    pub fn undo_last_delete(&self) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute("UPDATE clips SET deleted_at = 0 WHERE deleted_at > ?1 AND deleted_at = (SELECT MAX(deleted_at) FROM clips)", [Local::now().timestamp_millis()-300_000]).map_err(|e| e.to_string())
    }

    pub fn purge_expired_deleted(&self, max_age_ms: i64, max_keep: usize) -> Result<usize, String> {
        self.purge_deleted_inner(max_age_ms, max_keep, true, Some(&self.paths.bootstrap))
    }

    fn purge_deleted_inner(
        &self, max_age_ms: i64, max_keep: usize, sweep_assets: bool, bootstrap: Option<&Path>,
    ) -> Result<usize, String> {
        if self.pause.is_maintenance_paused() {
            return Ok(0);
        }
        let _files = self.file_gate.lock().map_err(|e| e.to_string())?;
        let gen_before = self.generation();
        if self.pause.is_maintenance_paused() {
            return Ok(0);
        }
        if let Some(boot) = bootstrap {
            crate::backup::sweep_deferred_relocation_if_any(boot, self.paths.config_dir.as_deref());
        }
        let conn = self.conn.lock().map_err(migration_error)?;
        let tombstones: Vec<(i64, String, String)> = {
            if self.pause.is_maintenance_paused() || self.generation() != gen_before {
                return Ok(0);
            }
            if sweep_assets {
                crate::backup::sweep_pending_orphan_assets(&conn, &self.data_dir(), false)?;
            }
            let list = conn.prepare("SELECT id,image_path,thumb_path FROM clips WHERE deleted_at = 1")
                .map_err(|e| e.to_string())?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|e| e.to_string())?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|e| e.to_string())?;
            list
        };
        let mut purged_tombstones = 0usize;
        let mut pending_soft = Vec::new();
        let mut removed = 0usize;
        {
            if self.pause.is_maintenance_paused() || self.generation() != gen_before {
                return Ok(purged_tombstones);
            }
            let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
            let cutoff = Local::now().timestamp_millis().saturating_sub(max_age_ms);
            // 容量按完整批次回收；deleted_at = 1 为物理擦除墓碑队列，仅在磁盘文件确认删除后移除。
            let predicate = "deleted_at > 1 AND (deleted_at <= ?1 OR ?2 = 0 OR (deleted_at < (SELECT MAX(deleted_at) FROM clips WHERE deleted_at > 1) AND deleted_at <= COALESCE((SELECT deleted_at FROM clips WHERE deleted_at > 1 ORDER BY deleted_at DESC,id DESC LIMIT 1 OFFSET ?2),0)))";
            let rows: Vec<(i64, String, String)> = tx
                .prepare(&format!("SELECT id,image_path,thumb_path FROM clips WHERE {predicate}"))
                .map_err(|e| e.to_string())?
                .query_map(params![cutoff, max_keep as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|e| e.to_string())?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|e| e.to_string())?;
            for (id, img, thumb) in rows {
                if !img.is_empty() || !thumb.is_empty() {
                    tx.execute("UPDATE clips SET deleted_at = 1, ocr_text = '' WHERE id = ?1", params![id])
                        .map_err(|e| e.to_string())?;
                    pending_soft.push((id, img, thumb));
                } else {
                    removed += tx.execute("DELETE FROM clips WHERE id = ?1", params![id])
                        .map_err(|e| e.to_string())?;
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
        }
        if pending_soft.is_empty() && tombstones.is_empty() { return Ok(removed); }
        let mut refs = ImageReferences::load(&conn, &self.data_dir())?;
        for (id, img, thumb) in tombstones {
            if self.erase_tombstone(&conn, &mut refs, id, &img, &thumb, gen_before).is_ok() {
                purged_tombstones += 1;
            }
        }
        for (id, image, thumb) in pending_soft {
            if self.erase_tombstone_with_mode(&conn, &mut refs, id, &image, &thumb, gen_before, false).is_ok() {
                removed += 1;
            }
        }
        Ok(removed + purged_tombstones)
    }

    #[cfg(test)]
    pub fn ensure_app_icon(&self, source_exe: &str) -> Option<PathBuf> {
        self.ensure_icon_at_generation(source_exe, self.generation())
    }

    pub fn ensure_icon_at_generation(&self, source_exe: &str, generation: u64) -> Option<PathBuf> {
        use std::path::Component;
        if self.generation() != generation || self.pause.is_maintenance_paused() || source_exe.is_empty() {
            return None;
        }
        let path = Path::new(source_exe);
        if crate::fs_guard::is_unc_like(path)
            || path.components().any(|c| matches!(c, Component::ParentDir))
        {
            return None;
        }
        let data_dir = self.data_dir();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        {
            let managed_icons = data_dir.join("app_icons");
            if crate::fs_guard::is_strict_managed_child_file(path, &managed_icons, false)
                || crate::backup::is_trusted_ecopaste_asset_path(
                    path,
                    self.paths.config_dir.as_deref(),
                    false,
                )
            {
                return Some(path.to_path_buf());
            }
            return None;
        }
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return None;
        }
        let hash = Self::sha256_hex(source_exe.to_lowercase().as_bytes());
        let icons_dir = data_dir.join("app_icons");
        let icon_fname = format!("app_{}.png", &hash[..24]);
        let target = icons_dir.join(&icon_fname);
        if crate::fs_guard::is_strict_managed_child_file(&target, &icons_dir, false) {
            return Some(target);
        }
        // 外部 EXE 图标提取不持有 file_gate，防止慢盘或挂起磁盘阻塞剪贴板采集。
        let (w, h, pixels) = crate::clipboard::extract_exe_icon_rgba(path)?;
        let buf: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_raw(w, h, pixels)?;
        let dyn_img = image::DynamicImage::ImageRgba8(buf);
        let _files = self.file_gate.lock().ok()?;
        if self.generation() != generation || self.pause.is_maintenance_paused() {
            return None;
        }
        let icons_dir = self.data_dir().join("app_icons");
        let target = icons_dir.join(&icon_fname);
        if crate::fs_guard::is_strict_managed_child_file(&target, &icons_dir, false) {
            return Some(target);
        }
        crate::backup::encode_png_to_managed_asset(&icons_dir, &icon_fname, false, &dyn_img).ok()
    }

    /// 只读扫描并导入本机原 EcoPaste 的历史记录与收藏夹（幂等去重，不修改原库）
    pub fn import_from_ecopaste(&self) -> Result<ImportReport, String> {
        if let Some(root) = std::env::var_os("LOCALAPPDATA").and_then(|p| detect_modern_ecopaste_root_at(&PathBuf::from(p).join("com.ayangweb.eco-paste"))) {
            return self.import_ecopaste_at(&root, true);
        }
        let root = detect_ecopaste_data_dir().ok_or("未找到新版 clipboard.db 或旧版 EcoPaste.db，请检查 EcoPaste 存储目录")?;
        self.import_ecopaste_at(&root, false)
    }

    fn import_ecopaste_at(&self, root: &Path, modern: bool) -> Result<ImportReport, String> {
        if self.pause.is_maintenance_paused() || self.is_degraded_fallback() || self.is_policy_untrusted() {
            return Err("当前处于维护或保护模式，暂不可导入 EcoPaste 历史".into());
        }
        let gen_before = self.generation();
        if crate::fs_guard::is_unc_like(root) { return Err("不支持远程导入目录".into()); }
        crate::fs_guard::ensure_dir_not_reparse(root, "EcoPaste 目录")?;
        let db = root.join(if modern { "db/clipboard.db" } else { "EcoPaste.db" });
        if (modern && crate::fs_guard::is_reparse_or_symlink(&root.join("db"))?) || crate::fs_guard::is_reparse_or_symlink(&db)? {
            return Err("拒绝导入重解析路径".into());
        }
        let src = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
        src.busy_timeout(std::time::Duration::from_millis(3000)).map_err(|e| e.to_string())?;
        let cols = if modern { src.prepare("PRAGMA table_info(clipboard_items)").map_err(|e|e.to_string())?.query_map([],|r|r.get::<_,String>(1)).map_err(|e|e.to_string())?.collect::<rusqlite::Result<Vec<_>>>().map_err(|e|e.to_string())? } else { Vec::new() };
        let extra = ["is_pinned", "use_count", "group_id"].map(|c| if cols.iter().any(|v|v==c) { if c=="group_id" { "CAST(COALESCE(i.group_id,'') AS TEXT)".into() } else { format!("COALESCE(i.{c}, 0)") } } else if c=="group_id" { "''".into() } else { "0".into() }).join(",");
        let sql = if modern {
            format!("SELECT i.kind,COALESCE(i.sub_kind,''),i.content,COALESCE(i.search_text,''),COALESCE(i.summary,''),COALESCE(i.width,0),COALESCE(i.height,0),i.is_favorite,COALESCE(i.note,''),i.created_at,i.updated_at,COALESCE(a.name,''),COALESCE(i.source_app_id,''),COALESCE(a.icon_file,''),{extra} FROM clipboard_items i LEFT JOIN clipboard_apps a ON a.id = i.source_app_id ORDER BY i.created_at,i.rowid")
        } else {
            let columns = src.prepare("PRAGMA table_info(history)").map_err(|e| e.to_string())?.query_map([], |r| r.get::<_,String>(1)).map_err(|e| e.to_string())?.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
            let note = if columns.iter().any(|c| c == "note") { "COALESCE(note,'')" } else { "''" };
            let sub = if columns.iter().any(|c| c == "subtype") { "COALESCE(subtype,'')" } else { "''" };
            format!("SELECT type,{sub},COALESCE(value,''),COALESCE(search,''),'',COALESCE(width,0),COALESCE(height,0),COALESCE(favorite,0),{note},CAST(createTime AS TEXT),CAST(createTime AS TEXT),'EcoPaste导入','','',0,0,'' FROM history ORDER BY createTime,rowid")
        };
        let mut statement = src.prepare(&sql).map_err(|e| format!("读取 EcoPaste 表失败: {e}"))?;
        let mut rows = statement.query([]).map_err(|e| e.to_string())?;
        let files=self.file_gate.lock().map_err(migration_error)?;
        let policy = self.load_settings().secret_policy;
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        if self.pause.is_maintenance_paused() || self.is_degraded_fallback() || self.is_policy_untrusted() || self.generation() != gen_before {
            return Err("数据目录已切换或进入保护模式，已中止 EcoPaste 导入".into());
        }
        Self::ensure_db_instance_id(&conn).map_err(migration_error)?;
        let mut staged = StagedImageFilesGuard {
            data_dir: self.data_dir(),
            db_instance_id: Self::db_instance_id(&conn)?,
            stage_names: Vec::new(),
            files: Vec::new(),
            committed: false,
        };
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut group_map = std::collections::HashMap::new();
        if modern && src.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='clipboard_groups')",[],|r|r.get::<_,bool>(0)).map_err(|e|e.to_string())? {
            let mut groups = src.prepare("SELECT CAST(id AS TEXT),name,sort_order FROM clipboard_groups ORDER BY sort_order,rowid").map_err(|e|e.to_string())?;
            let rows = groups.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?))).map_err(|e|e.to_string())?;
            for row in rows {
                let (eco_id,name,order)=row.map_err(|e|e.to_string())?;
                let trimmed=name.trim();
                if trimmed.is_empty() { continue; }
                let name: String=trimmed.chars().take(24).collect();
                tx.execute("INSERT INTO groups(eco_id,name,sort_order,created_at) VALUES(?1,?2,?3,?4) ON CONFLICT(name) DO NOTHING",params![eco_id,name,order,Local::now().timestamp_millis()]).map_err(|e|e.to_string())?;
                let id=tx.query_row("SELECT id FROM groups WHERE name=?1",[name],|r|r.get::<_,i64>(0)).map_err(|e|e.to_string())?;
                group_map.insert(eco_id,id);
            }
        }
        let mut report = ImportReport { imported: 0, skipped: 0, total_scanned: 0 };
        {
            let mut insert = tx.prepare("INSERT INTO clips(kind,sub_kind,content,preview,ocr_text,note,hash,image_path,thumb_path,width,height,char_count,source_app,source_exe,pinned,deleted_at,created_at,updated_at,top_pinned,use_count,group_id,hash_ver,is_sensitive)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'',?9,?10,?11,?12,?13,?14,0,?15,?16,?17,?18,?19,?20,?23)
                ON CONFLICT(hash) DO UPDATE SET deleted_at=0,is_sensitive=MAX(clips.is_sensitive,excluded.is_sensitive),pinned=MAX(clips.pinned,excluded.pinned),
                top_pinned=MAX(clips.top_pinned,excluded.top_pinned),use_count=MAX(clips.use_count,excluded.use_count),
                group_id=CASE WHEN clips.group_id=0 THEN excluded.group_id ELSE clips.group_id END,
                note=CASE WHEN excluded.note!='' THEN excluded.note ELSE clips.note END,
                sub_kind=CASE WHEN excluded.sub_kind!='' THEN excluded.sub_kind ELSE clips.sub_kind END,
                ocr_text=CASE WHEN clips.ocr_text='' THEN excluded.ocr_text ELSE clips.ocr_text END,
                hash_ver=MAX(clips.hash_ver,excluded.hash_ver),
                preview=CASE WHEN excluded.kind='files' THEN excluded.preview ELSE clips.preview END,
                image_path=CASE WHEN ?22 THEN excluded.image_path ELSE clips.image_path END,
                content=CASE WHEN ?22 THEN excluded.content ELSE clips.content END,
                source_app=CASE WHEN ?21 THEN excluded.source_app ELSE clips.source_app END,
                source_exe=CASE WHEN ?21 THEN excluded.source_exe ELSE clips.source_exe END,
                updated_at=MAX(clips.updated_at,excluded.updated_at) WHERE clips.deleted_at != 1").map_err(|e| e.to_string())?;
            while let Some(row) = rows.next().map_err(|e| e.to_string())? {
                report.total_scanned += 1;
                let string = |n| row.get::<_,String>(n).map_err(|e| e.to_string());
                let mut kind = string(0)?;
                let mut sub = string(1)?;
                let mut content = string(2)?;
                let search = string(3)?;
                let summary = string(4)?;
                let mut width: i32 = row.get(5).map_err(|e| e.to_string())?;
                let mut height: i32 = row.get(6).map_err(|e| e.to_string())?;
                let pinned: i64 = row.get(7).map_err(|e| e.to_string())?;
                let note = string(8)?;
                let created = parse_ecopaste_time(&string(9)?);
                let updated = parse_ecopaste_time(&string(10)?);
                let raw_source = string(11)?;
                let mut source_exe = string(12)?;
                let source = if !raw_source.trim().is_empty() {
                    raw_source
                } else {
                    Path::new(&source_exe).file_name().and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty()).unwrap_or("EcoPaste导入").to_string()
                };
                let top_pinned: i64 = row.get(14).map_err(|e|e.to_string())?;
                let use_count: i64 = row.get(15).map_err(|e|e.to_string())?;
                let group_id = group_map.get(&string(16)?).copied().unwrap_or(0);
                let icon = string(13)?;
                if modern && !icon.is_empty() {
                    let icon_path = root.join("resources/app-icons").join(Path::new(&icon).file_name().unwrap_or_default());
                    if icon_path.is_file() { source_exe = icon_path.to_string_lossy().into_owned(); }
                }
                let sensitive = policy != "off" && [&content, &search, &summary, &note]
                    .iter().any(|v| crate::secrets::contains_secret(v));
                if policy == "skip" && sensitive { report.skipped += 1; continue; }
                let rich_kind = if kind == "html" || sub == "html" { 1 } else if kind == "rtf" || sub == "rtf" { 2 } else { 0 };
                let payload = (rich_kind != 0 && content.len() <= crate::clipboard::RICH_LIMIT).then(||content.as_bytes().to_vec());
                if kind == "html" || kind == "rtf" { sub = kind.clone(); kind = "text".into(); }
                let staged_mark = (staged.files.len(), staged.stage_names.len());
                let mut managed_original=false;let mut version=0;let (hash,preview,image_path,ocr,chars) = match kind.as_str() {
                    "text" => {
                        if sub == "html" || sub == "rtf" { content = if !search.trim().is_empty() { search.clone() } else if !summary.trim().is_empty() { summary } else if sub == "html" { crate::content::format_html_readable(content.as_bytes()) } else { content }; }
                        if content.trim().is_empty() { report.skipped += 1; continue; }
                        let detected=detect_text_sub_kind(&content);
                        if !detected.is_empty() { sub=detected.into(); }
                        (Self::compute_kind_content_hash("text", &content),Self::make_preview(&content,240),String::new(),String::new(),content.chars().count() as i32)
                    }
                    "files" => {
                        let paths = if modern { content.lines().filter(|p| !p.trim().is_empty()).map(str::to_owned).collect() } else { parse_json_string_array(&content) };
                        if paths.is_empty() { report.skipped += 1; continue; }
                        let ephemeral=paths.len()==1 && clipboard::is_ephemeral_clipboard_image(&paths[0]);
                        if let Some(snap)=ephemeral.then(||decode_file(Path::new(&paths[0]))).flatten() {
                            if let ClipboardSnapshot::Image { hash, .. } = &snap {
                                if tx.query_row("SELECT EXISTS(SELECT 1 FROM clips WHERE hash=?1 AND deleted_at=1)", [hash], |r| r.get::<_,bool>(0)).map_err(migration_error)? {
                                    report.skipped += 1;
                                    continue;
                                }
                            }
                            let path=store_original_staged(&mut staged,&snap)?;let ClipboardSnapshot::Image{hash,width:w,height:h,..}=snap else{unreachable!()};
                            managed_original=true;kind="image".into();content=path.to_string_lossy().into_owned();width=w as i32;height=h as i32;version=2;
                            (hash,format!("图片 {width} × {height}"),content.clone(),search,0)
                        }else if ephemeral && pinned==0 && top_pinned==0 && note.trim().is_empty() && group_id==0 && !Path::new(&paths[0]).is_file(){report.skipped+=1;continue;}
                        else{version=2;content=paths.join("\n");(Self::compute_kind_content_hash("files", &content),Self::format_files_preview(&paths),String::new(),String::new(),paths.len() as i32)}
                    }
                    "image" => {
                        let path = if modern {
                            let name = Path::new(&content).file_name().and_then(|s| s.to_str()).unwrap_or("");
                            let shard = name.get(..2).unwrap_or("00");
                            root.join("resources/clipboard-images/origin").join(shard).join(name)
                        } else if Path::new(&content).is_absolute() { PathBuf::from(&content) } else { root.join("images").join(&content) };
                        if !path.is_file() { report.skipped += 1; continue; }
                        content = path.to_string_lossy().into_owned();
                        let hash=if let Some(ClipboardSnapshot::Image{hash,width:w,height:h,..})=decode_file(&path){version=2;width=w as i32;height=h as i32;hash}else{Self::compute_kind_content_hash("ecoimg", &content)};
                        (hash,format!("图片 {width} × {height}"),content.clone(),search,0)
                    }
                    _ => { report.skipped += 1; continue; }
                };
                let sensitive = sensitive || (policy != "off" && crate::secrets::contains_secret(&content));
                if policy == "skip" && sensitive { staged.rollback_since(staged_mark.0, staged_mark.1); report.skipped += 1; continue; }
                let previous=tx.query_row("SELECT source_app,source_exe,image_path FROM clips WHERE hash=?1",[&hash],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional().map_err(migration_error)?;let exists=previous.is_some();
                let replace_source=previous.as_ref().is_none_or(|(app,exe,_)|(!authoritative(app) && (authoritative(&source) || app.is_empty() || app=="EcoPaste导入")) || (app==&source && exe.is_empty()));
                let adopt=managed_original && previous.as_ref().is_none_or(|(_,_,old)|!Path::new(old).is_file() || !clipboard::path_under_dir(Path::new(old),&self.data_dir().join("images")));
                if insert.execute(params![kind,sub,content,preview,ocr,note.trim(),hash,image_path,width,height,chars,source,source_exe,pinned,created,updated,top_pinned,use_count.max(0),group_id,version,replace_source,adopt,sensitive]).map_err(|e| e.to_string())? == 0 {
                    staged.rollback_since(staged_mark.0, staged_mark.1);
                    report.skipped += 1;
                    continue;
                }
                if let Some(payload)=payload {
                    let id=tx.query_row("SELECT id FROM clips WHERE hash=?1",[&hash],|r|r.get::<_,i64>(0)).map_err(|e|e.to_string())?;
                    let (html,rtf)=if rich_kind==1 { (payload.as_slice(),&[][..]) } else { (&[][..],payload.as_slice()) };
                    tx.execute("INSERT INTO clip_payloads(clip_id,html_blob,rtf_blob) VALUES(?1,?2,?3) ON CONFLICT(clip_id) DO UPDATE SET html_blob=CASE WHEN length(excluded.html_blob)>0 THEN excluded.html_blob ELSE html_blob END, rtf_blob=CASE WHEN length(excluded.rtf_blob)>0 THEN excluded.rtf_blob ELSE rtf_blob END",params![id,html,rtf]).map_err(|e|e.to_string())?;
                    tx.execute("UPDATE clips SET rich_flags=rich_flags | ?2 WHERE id=?1",params![id,rich_kind]).map_err(|e|e.to_string())?;
                }
                if exists { report.skipped += 1; } else { report.imported += 1; }
            }
        }
        if self.pause.is_maintenance_paused() || self.is_degraded_fallback() || self.is_policy_untrusted() || self.generation() != gen_before {
            return Err("数据目录已切换或进入保护模式，已取消 EcoPaste 导入事务".into());
        }
        tx.commit().map_err(|e| e.to_string())?;
        staged.commit();
        self.clear_masked_thumbnails(&conn, None, Some(gen_before))?;
        let trust_res = if self.generation() == gen_before && !self.is_degraded_fallback() {
            Self::try_register_trusted_ecopaste_root(root, self.paths.config_dir.as_deref())
                .map_err(|e| format!("历史已导入，但保存 EcoPaste 资源信任记录失败：{e}"))
        } else {
            Ok(())
        };
        drop(conn);drop(files);let _=self.run_phase_a_fast_clean();self.wake_phase_b();
        trust_res?;
        Ok(report)
    }
}

static IMPORTED_ECOPASTE_ROOTS: std::sync::OnceLock<Mutex<std::collections::HashSet<PathBuf>>> =
    std::sync::OnceLock::new();
const TRUSTED_ECOPASTE_ROOTS_FILE: &str = "trusted_ecopaste_roots.dpapi";

impl Storage {
    pub fn register_trusted_ecopaste_root(root: &Path, config_dir: Option<&Path>) {
        let _ = Self::try_register_trusted_ecopaste_root(root, config_dir);
    }

    fn try_register_trusted_ecopaste_root(root: &Path, config_dir: Option<&Path>) -> Result<(), String> {
        let canon = root.canonicalize().map_err(|e| format!("解析 EcoPaste 目录失败: {e}"))?;
        if let Some(cfg) = config_dir {
            let mut list = Self::load_persisted_ecopaste_roots(cfg);
            if !list.iter().any(|p| p == &canon) {
                list.push(canon.clone());
                let bytes = serde_json::to_vec(&list).map_err(|e| format!("序列化信任目录失败: {e}"))?;
                let enc = crate::secrets::dpapi_seal_local_receipt(&bytes)?;
                let target = cfg.join(TRUSTED_ECOPASTE_ROOTS_FILE);
                crate::fs_guard::write_exclusive_temp_and_replace(
                    cfg,
                    TRUSTED_ECOPASTE_ROOTS_FILE,
                    &target,
                    &enc,
                )?;
            }
        }
        if let Ok(mut set) = IMPORTED_ECOPASTE_ROOTS
            .get_or_init(|| Mutex::new(std::collections::HashSet::new()))
            .lock()
        {
            set.insert(canon);
        }
        Ok(())
    }

    fn load_persisted_ecopaste_roots(config_dir: &Path) -> Vec<PathBuf> {
        let path = config_dir.join(TRUSTED_ECOPASTE_ROOTS_FILE);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return Vec::new();
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Vec::new();
        }
        let Ok(cipher) = fs::read(&path) else {
            return Vec::new();
        };
        let Ok(plain) = crate::secrets::dpapi_open_local_receipt(&cipher) else {
            return Vec::new();
        };
        serde_json::from_slice::<Vec<PathBuf>>(&plain)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.canonicalize().ok())
            .collect()
    }

    pub fn known_local_ecopaste_roots(config_dir: Option<&Path>) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if let Ok(c) = p.canonicalize() {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        };
        if let Some(lock) = IMPORTED_ECOPASTE_ROOTS.get() {
            if let Ok(set) = lock.lock() {
                for p in set.iter() {
                    push_unique(p.clone());
                }
            }
        }
        if let Some(cfg) = config_dir {
            for p in Self::load_persisted_ecopaste_roots(cfg) {
                push_unique(p);
            }
        }
        out
    }
}

static DELETE_BATCH: AtomicI64 = AtomicI64::new(0);
fn next_delete_batch_token() -> i64 {
    let now = Local::now().timestamp_millis();
    DELETE_BATCH.fetch_max(now, Ordering::SeqCst);
    DELETE_BATCH.fetch_add(1, Ordering::SeqCst) + 1
}

fn detect_modern_ecopaste_root_at(package: &Path) -> Option<PathBuf> {
    for env in ["prod", "dev"] {
        let default = package.join(env);
        if let Ok(json) = fs::read_to_string(default.join("storage.json")) {
            if let Some(path) = extract_json_string_field(&json, "dataDir") {
                let path = PathBuf::from(path);
                if path.join("db/clipboard.db").is_file() { return Some(path); }
            }
        }
        if default.join("db/clipboard.db").is_file() { return Some(default); }
    }
    None
}

/// 从 %APPDATA%\com.ayangweb.EcoPaste\.store.json 中自动探测 EcoPaste 真实数据目录
fn detect_ecopaste_data_dir() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let default_dir = PathBuf::from(appdata).join("com.ayangweb.EcoPaste");
    detect_ecopaste_data_dir_at(&default_dir)
}

fn detect_ecopaste_data_dir_at(default_dir: &Path) -> Option<PathBuf> {
    let store_json = default_dir.join(".store.json");

    if let Ok(content) = fs::read_to_string(&store_json) {
        if let Some(custom) = extract_json_string_field(&content, "saveDataDir") {
            let p = PathBuf::from(custom);
            if p.join("EcoPaste.db").exists() {
                return Some(p);
            }
        }
    }

    if default_dir.join("EcoPaste.db").exists() {
        return Some(default_dir.to_path_buf());
    }
    None
}

/// 用标准 JSON 解码处理转义及 UTF-16 代理对。
fn extract_json_string_field(json: &str, key: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    // EcoPaste 0.5 将存储目录放在 globalStore.env，兼容旧版顶层配置。
    value.pointer("/globalStore/env").and_then(|env| env.get(key)).and_then(|v| v.as_str())
        .or_else(|| value.get(key).and_then(|v| v.as_str())).map(str::to_owned)
}

fn parse_json_string_array(input: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(input).unwrap_or_default()
        .into_iter().filter(|s| !s.is_empty()).collect()
}

fn parse_ecopaste_time(s: &str) -> i64 {
    let s = s.trim();
    if let Ok(value) = s.parse::<i64>() {
        let millis = if value.unsigned_abs() < 100_000_000_000 { value.checked_mul(1000) } else { Some(value) };
        if let Some(ms) = millis.filter(|&ms| chrono::DateTime::from_timestamp_millis(ms).is_some()) { return ms; }
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) { return dt.timestamp_millis(); }
    for format in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, format) {
            if let Some(dt) = Local.from_local_datetime(&naive).single() { return dt.timestamp_millis(); }
        }
    }
    Local::now().timestamp_millis()
}

struct MatchNeedle {
    chars: Vec<char>,
    cjk: bool,
}

impl MatchNeedle {
    fn new(keyword: &str) -> Self {
        let chars: Vec<char> = keyword.to_lowercase().chars().collect();
        let cjk = chars.iter().copied().any(is_cjk_script);
        Self { chars, cjk }
    }
}

fn match_range_with_needle(text: &str, needle: &[char]) -> Option<(usize, usize)> {
    if needle.is_empty() { return None; }
    let mut window = std::collections::VecDeque::with_capacity(needle.len());
    for (start, ch) in text.char_indices() {
        for lower in ch.to_lowercase() {
            window.push_back((lower, start, start + ch.len_utf8()));
            if window.len() > needle.len() { window.pop_front(); }
            if window.len() == needle.len() && window.iter().map(|x| x.0).eq(needle.iter().copied()) {
                return Some((window.front()?.1, window.back()?.2));
            }
        }
    }
    None
}

// 保留原文 UTF-8 边界，Unicode 小写展开也能定位；内存只随关键词长度增长。
pub fn match_range_icase(text: &str, keyword: &str) -> Option<(usize, usize)> {
    let needle: Vec<char> = keyword.to_lowercase().chars().collect();
    match_range_with_needle(text, &needle)
}

fn match_window_with_needle(content: &str, ocr: &str, note: &str, needle: &MatchNeedle) -> String {
    let window = |text: &str| {
        let (start, end) = match_range_with_needle(text, &needle.chars)?;
        let left = text[..start].char_indices().rev().nth(47).map_or(0, |x| x.0);
        let right = text[end..].char_indices().nth(48).map_or(text.len(), |x| end + x.0);
        Some(text[left..right].to_string())
    };
    [note, content, ocr].into_iter().find_map(window)
        .or_else(|| if needle.cjk { window(&normalize_cjk_ocr_spaces(ocr)) } else { None })
        .unwrap_or_default()
}

fn ensure_column(conn: &Connection, column: &str, declaration: &str) -> rusqlite::Result<()> {
    let columns = conn.prepare("PRAGMA table_info(clips)")?.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|name| name == column) { conn.execute_batch(&format!("ALTER TABLE clips ADD COLUMN {column} {declaration}"))?; }
    Ok(())
}

// 只允许重建指向 clips.id 的外部内容索引。独立 FTS 表的正文不能随索引删除。
pub fn is_valid_litepaste_clips_fts(conn: &Connection) -> Result<bool, String> {
    let mut stmt = conn.prepare(
        "SELECT lower(name),type FROM pragma_table_list WHERE schema='main'
         AND (lower(name)='clips_fts' OR lower(name) GLOB 'clips_fts_*')",
    ).map_err(migration_error)?;
    let mut rows = stmt.query([]).map_err(migration_error)?;
    let mut index = false;
    let mut shadows = false;
    while let Some(row) = rows.next().map_err(migration_error)? {
        let name: String = row.get(0).map_err(migration_error)?;
        let kind: String = row.get(1).map_err(migration_error)?;
        match (name.as_str(), kind.as_str()) {
            ("clips_fts", "virtual") => index = true,
            ("clips_fts_data" | "clips_fts_idx" | "clips_fts_docsize" | "clips_fts_config", "shadow") => {
                shadows = true;
            }
            _ => return Ok(false),
        }
    }
    if !index {
        return Ok(!shadows);
    }

    let sql: String = conn.query_row(
        "SELECT lower(sql) FROM main.sqlite_master WHERE type='table' AND lower(name)='clips_fts'",
        [], |r| r.get(0),
    ).map_err(migration_error)?;
    let Some((header, args)) = sql.trim().strip_suffix(')').and_then(|s| s.split_once('(')) else {
        return Ok(false);
    };
    let mut words = header.split_whitespace().rev();
    if words.next() != Some("fts5") || words.next() != Some("using")
        || sql.contains("/*") || sql.contains("--")
    {
        return Ok(false);
    }
    let mut content = false;
    let mut rowid = false;
    for arg in args.split(',') {
        let Some((key, value)) = arg.split_once('=') else { continue };
        match (key.trim(), value.trim()) {
            ("content", "'clips'" | "\"clips\"") if !content => content = true,
            ("content_rowid", "'id'" | "\"id\"") if !rowid => rowid = true,
            ("content" | "content_rowid", _) => return Ok(false),
            _ => {}
        }
    }
    if !content || !rowid {
        return Ok(false);
    }
    let mut stmt = conn.prepare(
        "SELECT lower(name) FROM pragma_table_xinfo('clips_fts','main') WHERE hidden=0 ORDER BY cid",
    ).map_err(migration_error)?;
    let columns = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(migration_error)?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(migration_error)?;
    Ok(columns == ["content", "ocr_text"]
        || columns == ["content", "ocr_text", "source_app"]
        || columns == ["content", "ocr_text", "source_app", "note"]
        || columns == ["content", "ocr_text", "note", "source_app"])
}

pub fn search_complete(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row("SELECT count(*)=4 AND
        (SELECT count(*) FROM pragma_table_xinfo('clips_fts','main') WHERE hidden=0)=4
        FROM main.sqlite_master WHERE
        (type='table' AND name='clips_fts' AND sql LIKE '%USING fts5%') OR
        (type='trigger' AND tbl_name='clips' AND name IN ('clips_ai','clips_ad','clips_au'))", [], |r| r.get(0))
}

// 每条 SQL 的固定参数只编译一次。KMP 直接消费小写字符流，不复制整条正文。
struct SearchNeedle {
    lower: String,
    prefix: Vec<usize>,
    cjk: bool,
}

impl SearchNeedle {
    fn new(value: &str) -> Self {
        let lower = value.to_lowercase();
        let bytes = lower.as_bytes();
        let mut prefix = vec![0; bytes.len()];
        let mut matched = 0;
        for i in 1..bytes.len() {
            while matched > 0 && bytes[i] != bytes[matched] { matched = prefix[matched - 1]; }
            if bytes[i] == bytes[matched] { matched += 1; }
            prefix[i] = matched;
        }
        let cjk = lower.chars().any(is_cjk_script);
        Self { lower, prefix, cjk }
    }

    fn contains(&self, bytes: impl Iterator<Item = u8>) -> bool {
        let needle = self.lower.as_bytes();
        let mut matched = 0;
        for b in bytes {
            while matched > 0 && b != needle[matched] { matched = self.prefix[matched - 1]; }
            if b == needle[matched] {
                matched += 1;
                if matched == needle.len() { return true; }
            }
        }
        false
    }

    fn matches(&self, text: &str, ocr: bool) -> bool {
        if self.lower.is_empty() { return true; }
        if text.is_ascii() {
            return self.lower.is_ascii() && self.contains(text.bytes().map(|b| b.to_ascii_lowercase()));
        }
        let fallback = ocr && self.cjk && text.contains(' ');
        // 大写 Sigma 的词尾形式依赖上下文，保持 str::to_lowercase 的原语义。
        if text.contains('Σ') {
            return text.to_lowercase().contains(&self.lower)
                || (fallback && normalize_cjk_ocr_spaces(text).to_lowercase().contains(&self.lower));
        }
        let lower_bytes = |c: char| {
            let mut buf = [0; 4];
            let n = c.encode_utf8(&mut buf).len();
            buf.into_iter().take(n)
        };
        self.contains(text.chars().flat_map(char::to_lowercase).flat_map(lower_bytes))
            || (fallback && self.contains(crate::ocr::win_native::cjk_ocr_chars(text)
                .flat_map(char::to_lowercase).flat_map(lower_bytes)))
    }
}

pub fn register_search_functions(conn: &Connection) -> rusqlite::Result<()> {
    for (name, ocr) in [("contains_icase", false), ("contains_ocr_icase", true)] {
        conn.create_scalar_function(name, 2,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            move |ctx| {
                let text = ctx.get_raw(0).as_str()?;
                let needle = ctx.get_or_create_aux(1, |value| {
                    value.as_str().map(SearchNeedle::new)
                })?;
                Ok(needle.matches(text, ocr))
            })?;
    }
    conn.create_scalar_function("match_window_icase", 4,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let needle = ctx.get_or_create_aux(3, |value| value.as_str().map(MatchNeedle::new))?;
            Ok(match_window_with_needle(ctx.get_raw(0).as_str()?, ctx.get_raw(1).as_str()?, ctx.get_raw(2).as_str()?, &needle))
        })?;
    Ok(())
}

pub fn initialize_search(conn: &Connection) -> rusqlite::Result<()> {
    prepare_search_columns(conn)?;
    initialize_search_index(conn)
}

pub fn prepare_search_columns(conn: &Connection) -> rusqlite::Result<()> {
    for column in ["sub_kind", "note", "source_exe"] { ensure_column(conn, column, "TEXT NOT NULL DEFAULT ''")?; }
    ensure_column(conn, "deleted_at", "INTEGER NOT NULL DEFAULT 0")?;
    register_search_functions(conn)
}

pub fn initialize_search_index(conn: &Connection) -> rusqlite::Result<()> {
    // 校验和重建共用事务，迁移合并时复用外层事务。
    let transaction = conn.is_autocommit().then(|| conn.unchecked_transaction()).transpose()?;
    let tx = conn;
    if !is_valid_litepaste_clips_fts(tx).map_err(|message| rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR), Some(message),
    ))? {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            Some("clips_fts 不是 LitePaste 外部内容索引，已拒绝重建索引".into()),
        ));
    }
    let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 2 || !search_complete(tx)? {
        tx.execute_batch("DROP TRIGGER IF EXISTS main.clips_ai; DROP TRIGGER IF EXISTS main.clips_ad; DROP TRIGGER IF EXISTS main.clips_au;
            DROP TABLE IF EXISTS main.clips_fts;
            CREATE VIRTUAL TABLE clips_fts USING fts5(content, ocr_text, source_app, note, content='clips', content_rowid='id', tokenize='trigram');
            CREATE TRIGGER clips_ai AFTER INSERT ON clips BEGIN
                INSERT INTO clips_fts(rowid,content,ocr_text,source_app,note) VALUES(new.id,new.content,new.ocr_text,new.source_app,new.note);
            END;
            CREATE TRIGGER clips_ad AFTER DELETE ON clips BEGIN
                INSERT INTO clips_fts(clips_fts,rowid,content,ocr_text,source_app,note) VALUES('delete',old.id,old.content,old.ocr_text,old.source_app,old.note);
            END;
            CREATE TRIGGER clips_au AFTER UPDATE OF content,ocr_text,source_app,note ON clips BEGIN
                INSERT INTO clips_fts(clips_fts,rowid,content,ocr_text,source_app,note) VALUES('delete',old.id,old.content,old.ocr_text,old.source_app,old.note);
                INSERT INTO clips_fts(rowid,content,ocr_text,source_app,note) VALUES(new.id,new.content,new.ocr_text,new.source_app,new.note);
            END;
            DROP INDEX IF EXISTS main.idx_clips_page; DROP INDEX IF EXISTS main.idx_clips_kind_page; DROP INDEX IF EXISTS main.idx_clips_pinned_page;
            CREATE INDEX idx_clips_page ON clips(deleted_at,updated_at DESC,id DESC);
            CREATE INDEX idx_clips_kind_page ON clips(deleted_at,kind,updated_at DESC,id DESC);
            CREATE INDEX idx_clips_pinned_page ON clips(deleted_at,pinned,updated_at DESC,id DESC);
            CREATE INDEX IF NOT EXISTS idx_clips_deleted_at ON clips(deleted_at) WHERE deleted_at > 0;
            INSERT INTO clips_fts(clips_fts) VALUES('rebuild');")?;
        if version < 2 {
            tx.pragma_update(None, "user_version", 2)?;
            let mut rows = tx.prepare("SELECT id,content FROM clips WHERE kind = 'text' AND sub_kind = ''")?;
            let mut rows = rows.query([])?;
            while let Some(row) = rows.next()? {
                let content: String = row.get(1)?;
                let kind = detect_text_sub_kind(&content);
                if !kind.is_empty() { tx.execute("UPDATE clips SET sub_kind = ?1 WHERE id = ?2", params![kind,row.get::<_,i64>(0)?])?; }
            }
        }
    }
    if let Some(own) = transaction {
        own.commit()?;
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    pub fn fixture() -> Storage {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join("storage-tests")
            .join(format!("{}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let mut store = Storage::open_at(root.join("data")).unwrap();
        store.paths.config_dir = Some(root.join("config"));
        store
    }

    thread_local! {
        static INTERRUPT_STAGE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn interrupt_image_stage(store: &Storage, step: u8) {
        INTERRUPT_STAGE.with(|point| {
            if point.get() == step {
                point.set(0);
                store.generation.fetch_add(1, Ordering::AcqRel);
            }
        });
    }

    #[test]
    fn interrupted_capture_removes_only_new_files() {
        let store = fixture();
        let images = store.data_dir().join("images");
        let pixel = [15, 23, 42, 255];
        let hash = clipboard::compute_static_rgba_hash(1, 1, &pixel);
        let capture = || store.upsert_image_snapshot_at_generation(
            pixel, None, 1, 1, &hash, "Editor", "", SourceTrust::Authoritative, Some(store.generation()),
        );
        for step in [1, 2] {
            INTERRUPT_STAGE.with(|point| point.set(step));
            let before = store.generation();
            assert!(capture().is_err());
            assert_eq!(store.generation(), before + 1);
            assert_eq!(store.total_count(), 0);
            assert!(fs::read_dir(&images).unwrap().next().is_none());
        }

        // 只缺缩略图时，失败回滚不得删除仍被旧记录引用的原图。
        let (id, original, _) = store.upsert_image(&pixel, None, 1, 1, "Camera").unwrap();
        let bytes = fs::read(&original).unwrap();
        let thumb = PathBuf::from(store.get_by_id(id).unwrap().unwrap().thumb_path);
        fs::remove_file(&thumb).unwrap();
        INTERRUPT_STAGE.with(|point| point.set(2));
        assert!(capture().is_err());
        assert_eq!(fs::read(original).unwrap(), bytes);
        assert!(!thumb.exists());
        assert_eq!(store.get_by_id(id).unwrap().unwrap().source_app, "Camera");
    }

    #[test]
    fn missing_thumbnail_reuses_pixel_equivalent_static_png() {
        let store = fixture();
        let pixel = [15, 23, 42, 255];
        let img = image::DynamicImage::ImageRgba8(ImageBuffer::from_raw(1, 1, pixel.to_vec()).unwrap());
        let mut png = crate::backup::encode_png_bytes(&img).unwrap();
        // 为原始 PNG 插入带有效 CRC 的 tEXt 块，像素不变。
        png.splice(33..33, *b"\0\0\0\x08tEXtKey\0Test\x24\x57\x72\xf2");
        let (id, original, _) = store.upsert_image(&pixel, Some(&png), 1, 1, "Camera").unwrap();
        let thumb = PathBuf::from(store.get_by_id(id).unwrap().unwrap().thumb_path);
        fs::remove_file(&thumb).unwrap();
        store.conn.lock().unwrap().execute("UPDATE clips SET deleted_at=123 WHERE id=?1", [id]).unwrap();
        let hash = clipboard::compute_static_rgba_hash(1, 1, &pixel);
        let outcome = store.upsert_image_snapshot(
            &pixel, None, 1, 1, &hash, "Editor", "", SourceTrust::Authoritative,
        ).unwrap();
        assert!(matches!(outcome, UpsertImageOutcome::UpdatedVisible { id: revived, .. } if revived == id));
        assert_eq!(fs::read(original).unwrap(), png);
        assert!(thumb.is_file());
        assert_eq!(store.conn.lock().unwrap().query_row(
            "SELECT deleted_at FROM clips WHERE id=?1", [id], |r| r.get::<_, i64>(0),
        ).unwrap(), 0);
    }

    #[test]
    fn rejected_image_insert_rolls_back_both_files() {
        let store = fixture();
        store.conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER reject_image BEFORE INSERT ON clips
             BEGIN SELECT RAISE(ABORT, 'reject image'); END;",
        ).unwrap();
        let err = store.upsert_image(&[10, 20, 30, 255], None, 1, 1, "Camera").unwrap_err();
        assert!(err.contains("reject image"), "{err}");
        assert_eq!(store.total_count(), 0);
        assert!(fs::read_dir(store.data_dir().join("images")).unwrap().next().is_none());
    }

    #[test]
    fn stale_capture_generation_writes_no_rows_or_images() {
        let store = fixture();
        let old = store.generation.fetch_add(1, Ordering::AcqRel);
        assert!(store.upsert_text_full_at_generation(
            "stale", "Editor", "", Some(b"<b>stale</b>"), None, false, Some(old),
        ).is_err());
        assert!(store.upsert_files_with_exe_at_generation(
            &[r"C:\stale.txt".into()], "Explorer", "", Some(old),
        ).is_err());
        let pixel = [15, 23, 42, 255];
        let hash = clipboard::compute_static_rgba_hash(1, 1, &pixel);
        assert!(store.upsert_image_snapshot_at_generation(
            pixel, None, 1, 1, &hash, "Editor", "", clipboard::SourceTrust::Authoritative, Some(old),
        ).is_err());
        assert_eq!(store.total_count(), 0);
        assert!(fs::read_dir(store.data_dir().join("images")).unwrap().next().is_none());
    }

    #[test]
    fn relay_echo_and_late_sync_preserve_authority() {
        let store=fixture();let pixel=[123,45,67,255];let hash=clipboard::compute_static_rgba_hash(1,1,&pixel);
        let capture=|app,trust|store.upsert_image_snapshot(&pixel,None,1,1,&hash,app,app,trust).unwrap();
        let UpsertImageOutcome::Inserted{id,..}=capture("PixPin.exe",SourceTrust::Authoritative) else{panic!()};
        let set_age=|age|{let time=Local::now().timestamp_millis()-age;store.conn.lock().unwrap().execute("UPDATE clips SET updated_at=?1 WHERE id=?2",params![time,id]).unwrap();time};
        for (age,trust) in [(300,SourceTrust::Relay),(8000,SourceTrust::FallbackForeground)]{let time=set_age(age);assert!(matches!(capture("SyncClipboard",trust),UpsertImageOutcome::AbsorbedSilent{..}));let row=store.get_by_id(id).unwrap().unwrap();assert_eq!(row.updated_at,time);assert_eq!(row.source_app,"PixPin.exe");assert_eq!(row.source_exe,"PixPin.exe");}
        set_age(600_000);
        assert!(matches!(capture("SyncClipboard",SourceTrust::Relay), UpsertImageOutcome::AbsorbedSilent { .. }));
        store.upsert_image_snapshot(&pixel,None,1,1,&hash,"pixpin.EXE","",SourceTrust::Authoritative).unwrap();
        assert_eq!(store.get_by_id(id).unwrap().unwrap().source_exe,"PixPin.exe");
        capture("PixPin.exe",SourceTrust::Authoritative);
        store.upsert_text("newer", "Editor").unwrap();
        set_age(290_000);
        assert!(matches!(capture("SyncClipboard",SourceTrust::Relay),UpsertImageOutcome::AbsorbedSilent{..}));
        set_age(310_000);
        assert!(matches!(capture("SyncClipboard",SourceTrust::Relay),UpsertImageOutcome::UpdatedVisible{..}));
        assert_eq!(store.get_by_id(id).unwrap().unwrap().source_app,"PixPin.exe");
        for touch in [false,true] {
            let time=set_age(600_000);
            clipboard::record_clip_writeback(&hash,touch);
            assert!(matches!(capture("SyncClipboard",SourceTrust::Relay),UpsertImageOutcome::AbsorbedSilent{..}));
            assert_eq!(store.get_by_id(id).unwrap().unwrap().updated_at,time);
        }
        assert_eq!(store.total_count(),2);
        let pixel=[128,22,10,255];let hash=clipboard::compute_static_rgba_hash(1,1,&pixel);let UpsertImageOutcome::Inserted{id,..}=store.upsert_image_snapshot(&pixel,None,1,1,&hash,"SyncClipboard","",SourceTrust::Relay).unwrap()else{panic!()};assert_eq!(store.get_by_id(id).unwrap().unwrap().source_app,"SyncClipboard");
    }
    #[test]
    fn external_fts_requires_litepaste_columns_content_and_rowid() {
        for (args, valid) in [
            (r#"content, ocr_text, content = "clips", content_rowid = "id""#, true),
            ("payload, content='clips', content_rowid='id'", false),
            ("content, ocr_text, content='other', content_rowid='id'", false),
            ("content, ocr_text, content='clips', content_rowid='rowid'", false),
            ("content, ocr_text, content='clips'", false),
            ("content, ocr_text, content=''", false),
            ("content, ocr_text", false),
        ] {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(&format!(
                "CREATE TABLE clips(id INTEGER PRIMARY KEY,content TEXT,ocr_text TEXT);
                 CREATE VIRTUAL TABLE clips_fts USING fts5({args});"
            )).unwrap();
            assert_eq!(is_valid_litepaste_clips_fts(&conn).unwrap(), valid, "{args}");
        }
    }

    #[test]
    fn search_rebuild_preserves_an_ordinary_fts_namesake() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE clips_fts(payload TEXT);
                            INSERT INTO clips_fts VALUES('keep');").unwrap();
        let err = initialize_search_index(&conn).unwrap_err();
        assert!(err.to_string().contains("拒绝重建索引"));
        let value: String = conn.query_row("SELECT payload FROM clips_fts", [], |r| r.get(0)).unwrap();
        assert_eq!(value, "keep");
    }

    #[test]
    fn migration_preserves_fts_authority_and_shared_files(){
        let store=fixture();let root=store.data_dir();let (canonical,original,_)=store.upsert_image(&[3,5,7,255],None,1,1,"SyncClipboard").unwrap();let canonical_item=store.get_by_id(canonical).unwrap().unwrap();
        let external=root.join("external.png");image::RgbaImage::from_pixel(1,1,image::Rgba([3,5,7,255])).save_with_format(&external,image::ImageFormat::WebP).unwrap();let duplicate=root.join("images/duplicate.png");fs::copy(&external,&duplicate).unwrap();
        let conn=store.conn.lock().unwrap();conn.execute("UPDATE clips SET deleted_at=2,pinned=1,note='canonical note' WHERE id=?1",[canonical]).unwrap();
        for (key,app,path,ocr) in [("legacy1","PixPin.exe",&external,"searchable OCR"),("legacy2","EcoPaste导入",&duplicate,"")]{conn.execute("INSERT INTO clips(kind,content,preview,hash,source_app,image_path,width,height,created_at,updated_at,ocr_text,note) VALUES('image',?1,'图片 1 × 1',?2,?3,?1,1,1,1,2,?4,'legacy note')",params![path.to_string_lossy(),key,app,ocr]).unwrap();}drop(conn);
        let mut cache=HashMap::new();let (count,deleted)=store.run_phase_b_batch(14,&mut cache).unwrap();assert_eq!((count,deleted.len(),cache.len()),(2,2,1));let item=store.query("all","image","searchable",10).unwrap().0.remove(0);assert!(item.pinned);assert!(item.note.contains("canonical note"));assert_eq!(item.source_app,"PixPin.exe");assert_eq!(item.hash,canonical_item.hash);assert!(external.exists());assert!(Path::new(&item.image_path).exists());assert_eq!([duplicate,original].iter().filter(|p|p.exists()).count(),1);assert!(root.parent().unwrap().join("litepaste.pre_v06.db.bak").is_file());
        store.conn.lock().unwrap().execute("INSERT INTO clips_fts(clips_fts,rank) VALUES('integrity-check',1)",[]).unwrap();assert_eq!(store.run_phase_b_batch(14,&mut cache).unwrap().0,0);
        for finish_ocr in [true,false] {
            let (id,_,_)=store.upsert_image(&[42,finish_ocr as u8,9,255],None,1,1,"Editor").unwrap();
            store.conn.lock().unwrap().execute("UPDATE clips SET hash='pending', hash_ver=0 WHERE id=?1",[id]).unwrap();
            assert_eq!(store.run_phase_b_batch(14,&mut cache).unwrap().0,0);
            assert_eq!(store.get_by_id(id).unwrap().unwrap().hash,"pending");
            if finish_ocr {store.update_ocr_text(id,"识别完成").unwrap();} else {store.conn.lock().unwrap().execute("UPDATE clips SET created_at=created_at-31000 WHERE id=?1",[id]).unwrap();}
            assert!(store.run_phase_b_batch(14,&mut cache).unwrap().0>0);
            assert_ne!(store.get_by_id(id).unwrap().unwrap().hash,"pending");
        }
    }
    #[test]
    fn phase_a_compares_pixels_and_repairs_missing_original() {
        for (same,missing) in [(false,false),(true,false),(true,true)] {
            let store=fixture();let root=store.data_dir();let temp=root.join("ClipboardTmp");fs::create_dir(&temp).unwrap();
            let (first,original,_)=store.upsert_image(&[1,2,3,255],None,1,1,"PixPin.exe").unwrap();
            if missing {fs::remove_file(&original).unwrap();store.conn.lock().unwrap().execute("UPDATE clips SET image_path=?1 WHERE id=?2",params![root.join("lost.png").to_string_lossy(),first]).unwrap();}
            else {store.conn.lock().unwrap().execute("UPDATE clips SET hash='legacy',hash_ver=0 WHERE id=?1",[first]).unwrap();}
            let path=temp.join("fresh.png");let color=if same{[1,2,3,255]}else{[3,2,1,255]};image::RgbaImage::from_pixel(1,1,image::Rgba(color)).save(&path).unwrap();
            let second=store.upsert_files(&[path.to_string_lossy().into_owned()],"SyncClipboard").unwrap();store.conn.lock().unwrap().execute("UPDATE clips SET hash_ver=0 WHERE id=?1",[second]).unwrap();store.run_phase_a_fast_clean().unwrap();
            let rows=store.query("all","image","",10).unwrap().0;assert_eq!(rows.len(),if same{1}else{2});assert!(rows.iter().any(|r|r.id==first));
            if same {assert_eq!(Path::new(&rows[0].image_path),original);assert_eq!(image::open(original).unwrap().to_rgba8().into_raw(),color);}
            else {let other=rows.iter().find(|r|r.id==second).unwrap();assert_eq!(image::open(&other.image_path).unwrap().to_rgba8().into_raw(),color);}
        }
    }
    #[test]
    fn phase_b_isolates_bad_files_and_retries_hot_collisions() {
        let store=fixture();let root=store.data_dir();let (fresh,path,_)=store.upsert_image(&[90,60,30,255],None,1,1,"PixPin.exe").unwrap();
        let insert=|hash:&str,path:&Path|{let conn=store.conn.lock().unwrap();conn.execute("INSERT INTO clips(kind,content,preview,hash,image_path,width,height,created_at,updated_at) VALUES('image',?1,'image',?2,?1,1,1,1,1)",params![path.to_string_lossy(),hash]).unwrap();conn.last_insert_rowid()};
        let version=|id|store.conn.lock().unwrap().query_row("SELECT hash_ver FROM clips WHERE id=?1",[id],|r|r.get::<_,i64>(0)).unwrap();
        let old=insert("legacy duplicate",&path);let bad=root.join("corrupt.png");fs::write(&bad,b"not an image").unwrap();let broken=insert("corrupt",&bad);let unreadable=insert("directory",&root);
        let valid=root.join("distinct.png");image::RgbaImage::from_pixel(1,1,image::Rgba([8,7,6,255])).save(&valid).unwrap();let good=insert("valid",&valid);let another=insert("valid copy",&valid);
        let mut cache=HashMap::new();assert_eq!(store.run_phase_b_batch(14,&mut cache).unwrap(),(4,vec![(another,good)]));assert_eq!((version(broken),version(unreadable),version(good)),(1,1,2));assert_eq!(version(old),0);assert_eq!(version(fresh),2);
        assert_eq!(store.run_phase_b_batch(14,&mut cache).unwrap(),(0,vec![]));store.conn.lock().unwrap().execute("UPDATE clips SET created_at=1 WHERE id=?1",[fresh]).unwrap();
        assert_eq!(store.run_phase_b_batch(14,&mut cache).unwrap(),(1,vec![(old,fresh)]));assert!(path.is_file());assert_eq!(store.run_phase_b_batch(14,&mut cache).unwrap(),(0,vec![]));
    }
    #[test]
    fn snapshot_falls_back_to_data_directory() {
        let store=fixture();let root=store.data_dir();let parent=root.parent().unwrap();fs::create_dir(parent.join("litepaste.pre_v06.db.bak.partial")).unwrap();
        let conn=store.conn.lock().unwrap();store.pre_v06_snapshot(&conn).unwrap();store.pre_v06_snapshot(&conn).unwrap();
        let backup=Connection::open(root.join("litepaste.pre_v06.db.bak")).unwrap();assert_eq!(backup.query_row("PRAGMA quick_check",[],|r|r.get::<_,String>(0)).unwrap(),"ok");
    }
    #[test]
    fn phase_a_skips_new_shell_files_and_finishes_unchanged_legacy_previews() {
        let store=fixture();let temp=store.data_dir().join("AppData/Local/Temp");fs::create_dir_all(&temp).unwrap();
        let live=temp.join("diagram.png");image::RgbaImage::from_pixel(1,1,image::Rgba([10,20,30,255])).save(&live).unwrap();
        let version=|id|store.conn.lock().unwrap().query_row("SELECT hash_ver FROM clips WHERE id=?1",[id],|row|row.get::<_,i64>(0)).unwrap();
        let insert=|path:&Path|store.upsert_files(&[path.to_string_lossy().into_owned()],"explorer.exe").unwrap();
        let existing=insert(&live);let gone=temp.join("gone.png");let missing=insert(&gone);assert_eq!((version(existing),version(missing)),(2,2));
        store.conn.lock().unwrap().execute("UPDATE clips SET hash_ver=0,preview=content WHERE id=?1",[missing]).unwrap();
        assert_eq!(insert(&gone),missing);assert_eq!(version(missing),2);
        let legacy=insert(&store.data_dir().join("notes.txt"));store.conn.lock().unwrap().execute("UPDATE clips SET hash_ver=0 WHERE id=?1",[legacy]).unwrap();
        assert_eq!(store.run_phase_a_fast_clean().unwrap(),1);assert_eq!(version(legacy),2);assert_eq!(store.run_phase_a_fast_clean().unwrap(),0);
        for (id,path) in [(existing,live),(missing,gone)]{let item=store.get_by_id(id).unwrap().unwrap();assert_eq!(item.kind,"files");assert_eq!(Path::new(&item.content),path);assert_eq!(item.preview,path.file_name().unwrap().to_str().unwrap());}
    }
    #[test]
    fn managed_cleanup_checks_soft_deleted_same_name_aliases() {
        let store=fixture();let (id,path,_)=store.upsert_image(&[11,22,33,255],None,1,1,"Editor").unwrap();
        let name=path.file_name().unwrap().to_str().unwrap();let relative=format!("images/{}",name.to_uppercase());
        store.conn.lock().unwrap().execute("UPDATE clips SET image_path=?1,deleted_at=1 WHERE id=?2",params![relative,id]).unwrap();
        store.remove_managed_file(path.to_str().unwrap());assert!(path.is_file());
        let other=store.data_dir().join(name);fs::copy(&path,&other).unwrap();store.conn.lock().unwrap().execute("UPDATE clips SET image_path=?1 WHERE id=?2",params![other.to_string_lossy(),id]).unwrap();
        store.remove_managed_file(path.to_str().unwrap());assert!(!path.exists());assert!(other.is_file());
    }
    #[test]
    fn phase_a_cleans_only_unprotected_ephemeral_images() {
        let store=fixture(); let root=store.data_dir();let temp=root.join("ClipboardTmp");fs::create_dir(&temp).unwrap();
        let insert=|path:&Path| {
            let content=format!("\r\n  {}  \r\n",path.display());
            let id=store.upsert_files(std::slice::from_ref(&content),"Explorer").unwrap();
            store.conn.lock().unwrap().execute("UPDATE clips SET preview=?1,hash_ver=0 WHERE id=?2",params![content,id]).unwrap();id
        };
        let missing=insert(&temp.join("gone.png"));let orphan=root.join(format!("images/{}_thumb.png","a".repeat(64)));fs::write(&orphan,b"unused").unwrap();
        store.conn.lock().unwrap().execute("UPDATE clips SET thumb_path=?1 WHERE id=?2",params![orphan.to_string_lossy(),missing]).unwrap();
        let noted=insert(&temp.join("noted.png"));store.update_note(noted,"保留").unwrap();
        let pinned=insert(&temp.join("pinned.png"));store.toggle_pin(pinned).unwrap();
        let ordinary=root.join("drawing.apng");let live=temp.join("live.png");
        let pixels=image::RgbaImage::from_pixel(2,3,image::Rgba([20,100,180,255]));pixels.save_with_format(&ordinary,image::ImageFormat::Png).unwrap();pixels.save(&live).unwrap();
        let file=insert(&ordinary);let thumb=store.ensure_thumb_for_item(&store.get_by_id(file).unwrap().unwrap()).unwrap();
        let promoted=insert(&live);store.run_phase_a_fast_clean().unwrap();
        assert!(root.parent().unwrap().join("litepaste.pre_v06.db.bak").is_file());assert!(store.get_by_id(missing).unwrap().is_none());assert!(!orphan.exists());
        for (id,name) in [(noted,"noted.png"),(pinned,"pinned.png")] {let row=store.get_by_id(id).unwrap().unwrap();assert_eq!((row.kind.as_str(),row.preview.as_str()),("files",name));}
        let row=store.get_by_id(file).unwrap().unwrap();assert_eq!((row.kind.as_str(),row.preview.as_str()),("files","drawing.apng"));assert_eq!(Path::new(&row.thumb_path),thumb);assert!(thumb.is_file());
        let row=store.get_by_id(promoted).unwrap().unwrap();assert_eq!(row.kind,"image");assert!(Path::new(&row.image_path).starts_with(root.join("images")));assert_eq!(fs::read(row.image_path).unwrap(),fs::read(live).unwrap());
        assert_eq!(store.conn.lock().unwrap().query_row("SELECT hash_ver FROM clips WHERE id=?1",[promoted],|r|r.get::<_,i64>(0)).unwrap(),2);
    }
    #[test]
    fn ecopaste_files_skip_missing_promote_live_and_preserve_real_files() {
        let store=fixture();let root=store.data_dir().join("legacy");let temp=root.join("ClipboardTmp");fs::create_dir_all(&temp).unwrap();
        let source=Connection::open(root.join("EcoPaste.db")).unwrap();source.execute_batch("CREATE TABLE history(type TEXT,value TEXT,search TEXT,width INTEGER,height INTEGER,favorite INTEGER,createTime TEXT,note TEXT,subtype TEXT)").unwrap();
        let live=temp.join("live.png");let ordinary=root.join("real.png");let pixels=image::RgbaImage::from_pixel(3,2,image::Rgba([90,20,30,255]));pixels.save(&live).unwrap();pixels.save(&ordinary).unwrap();
        for path in [&temp.join("gone.png"),&live,&ordinary] {let value=serde_json::to_string(&[path.to_string_lossy()]).unwrap();source.execute("INSERT INTO history VALUES('files',?1,'',0,0,0,'2025-01-01','','')",[value]).unwrap();}
        for (name,favorite,note) in [("noted.png",0,"keep note"),("star.png",1,""),("opaque.png",0,"")] {
            let path=temp.join(name);if name=="opaque.png" {fs::write(&path,b"undecodable").unwrap();}let value=serde_json::to_string(&[path.to_string_lossy()]).unwrap();
            source.execute("INSERT INTO history VALUES('files',?1,'',0,0,?2,'2025-01-01',?3,'')",params![value,favorite,note]).unwrap();
        }drop(source);
        let report=store.import_ecopaste_at(&root,false).unwrap();assert_eq!((report.imported,report.skipped),(5,1));
        let rows=store.query("all","","",10).unwrap().0;let file=|name:&str|rows.iter().find(|row|row.kind=="files" && row.preview==name).unwrap();assert_eq!(file("noted.png").note,"keep note");assert!(file("star.png").pinned);file("real.png");file("opaque.png");
        let img=rows.iter().find(|row|row.kind=="image").unwrap();assert_eq!(img.hash,clipboard::compute_static_rgba_hash(3,2,pixels.as_raw()));assert_eq!(fs::read(&img.image_path).unwrap(),fs::read(&live).unwrap());assert!(Path::new(&img.image_path).starts_with(store.data_dir().join("images")));
        assert_eq!(store.conn.lock().unwrap().query_row("SELECT hash_ver FROM clips WHERE id=?1",[img.id],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert!(img.thumb_path.is_empty());clipboard::record_clip_writeback(&img.hash,false);
        assert!(matches!(store.upsert_image_snapshot(pixels.as_raw(),None,3,2,&img.hash,"SyncClipboard","",SourceTrust::Relay).unwrap(),UpsertImageOutcome::AbsorbedSilent{..}));
        assert_eq!(store.get_by_id(img.id).unwrap().unwrap().updated_at,img.updated_at);
    }
    #[test]
    fn rich_payloads_stay_cold_and_follow_deletion() {
        let store=fixture();
        let rich=vec![b'a';crate::clipboard::RICH_LIMIT];
        let id=store.upsert_text_full("https://example.org","browser","",Some(&rich),Some(b"{\\rtf1 test}"),true).unwrap();
        let row=store.query_filtered("all","",0,"updated","browser","",80).unwrap().0.remove(0);
        assert_eq!(row.sub_kind,"url"); assert_eq!(row.rich_flags,3); assert!(row.is_sensitive);
        assert_eq!(store.get_rich_payload(id).unwrap().0,rich);
        // 列表在冷表不可用时仍可查询，防止意外 JOIN 大载荷。
        store.conn.lock().unwrap().execute_batch("ALTER TABLE clip_payloads RENAME TO payloads_test").unwrap();
        assert_eq!(store.query("all","","",80).unwrap().1,1);
        store.conn.lock().unwrap().execute_batch("ALTER TABLE payloads_test RENAME TO clip_payloads").unwrap();
        store.soft_delete(id).unwrap(); assert!(!store.get_rich_payload(id).unwrap().0.is_empty());
        store.undo_last_delete().unwrap();
        store.delete(id).unwrap(); assert_eq!(store.get_rich_payload(id).unwrap(),(vec![],vec![]));
        for cleanup in 0..3 {
            let id=store.upsert_text_full("rich","editor","",Some(b"<b>rich</b>"),None,false).unwrap();
            match cleanup {
                0=>store.clear_unpinned().unwrap(),
                1=>{store.conn.lock().unwrap().execute("UPDATE clips SET updated_at=0 WHERE id=?1",[id]).unwrap();store.prune_history(0,1).unwrap();},
                _=>{store.soft_delete(id).unwrap();store.purge_expired_deleted(0,0).unwrap();}
            }
            assert!(store.get_rich_payload(id).unwrap().0.is_empty());
        }
        let oversized=vec![b'a';crate::clipboard::RICH_LIMIT+1];
        let id=store.upsert_text_full("limit","editor","",Some(&oversized),None,false).unwrap();
        assert_eq!(store.get_by_id(id).unwrap().unwrap().rich_flags,0);
    }
    #[test]
    fn source_filter_and_note_favorite() {
        let store=fixture(); let a=store.upsert_text("a","Editor").unwrap();store.upsert_text("b","Browser").unwrap();
        assert_eq!(store.query_filtered("all","",0,"updated","Editor","",80).unwrap().0[0].id,a);
        assert_eq!(store.list_source_apps().unwrap().len(),2);
        store.update_note(a,"note").unwrap(); assert!(!store.get_by_id(a).unwrap().unwrap().pinned);
        let settings=AppSettings { auto_favorite_on_note:true,secret_policy:"skip".into(),excluded_apps:"test.exe".into(),..Default::default() };
        store.save_settings(&settings).unwrap();assert_eq!(store.load_settings().secret_policy,"skip");
        store.update_note(a," ").unwrap();assert!(!store.get_by_id(a).unwrap().unwrap().pinned);
        store.update_note(a," saved ").unwrap();assert!(store.get_by_id(a).unwrap().unwrap().pinned);
    }

    #[test]
    fn top_pin_groups_and_use_count_sort() {
        let store=fixture();
        let a=store.upsert_text("alpha","test").unwrap();
        let b=store.upsert_text("beta","test").unwrap();
        let group=store.create_group(" 工作 😀 ").unwrap();
        assert!(store.create_group("工作 😀").is_err());
        assert!(store.create_group(" ").is_err());
        assert!(store.create_group(&"字".repeat(25)).is_err());
        store.rename_group(group,"新组").unwrap();
        store.set_item_group(a,group).unwrap();
        assert!(store.set_item_group(a,9999).is_err());
        assert_eq!(store.list_groups().unwrap()[0].item_count,1);
        store.record_item_use(b,false).unwrap(); store.record_item_use(b,false).unwrap();
        assert_eq!(store.query_filtered("all","",0,"use_count", "","",80).unwrap().0[0].id,b);
        assert!(store.toggle_top_pin(a).unwrap());
        for sort in ["updated","created","use_count"] { assert_eq!(store.query_filtered("all","",0,sort,"","",80).unwrap().0[0].id,a); }
        let filtered=store.query_filtered("all","text",group,"updated", "","alp",80).unwrap();
        assert_eq!(filtered.1,1); assert_eq!(filtered.0[0].group_name,"新组");
        assert_eq!(store.get_by_id(b).unwrap().unwrap().use_count,2);
        store.prune_history(1,0).unwrap();
        assert!(store.get_by_id(a).unwrap().is_some());
        store.soft_clear_unpinned().unwrap(); assert!(store.get_by_id(a).unwrap().is_some());
        store.clear_unpinned().unwrap(); assert!(store.get_by_id(a).unwrap().is_some());
        store.delete_group(group).unwrap(); assert_eq!(store.get_by_id(a).unwrap().unwrap().group_id,0);
        let reopened=Storage::open_at(store.data_dir()).unwrap();
        assert!(reopened.get_by_id(a).unwrap().unwrap().top_pinned);
    }

    #[test]
    fn ecopaste_import_groups_and_pinned_merge() {
        let store=fixture(); let root=store.data_dir().join("eco"); fs::create_dir_all(root.join("db")).unwrap();
        let src=Connection::open(root.join("db/clipboard.db")).unwrap();
        src.execute_batch("CREATE TABLE clipboard_apps(id TEXT,name TEXT,icon_file TEXT);
            CREATE TABLE clipboard_groups(id TEXT,name TEXT,sort_order INTEGER);
            INSERT INTO clipboard_groups VALUES('g1','测试组',1);
            CREATE TABLE clipboard_items(kind TEXT,sub_kind TEXT,content TEXT,search_text TEXT,summary TEXT,width INTEGER,height INTEGER,is_favorite INTEGER,note TEXT,created_at TEXT,updated_at TEXT,source_app_id TEXT,is_pinned INTEGER,use_count INTEGER,group_id TEXT);
            INSERT INTO clipboard_items VALUES('text','','导入内容','','',0,0,0,'','2025-01-01','2025-01-01','',1,7,'g1');").unwrap();
        src.execute("UPDATE clipboard_groups SET name=?1",[" 长".trim().repeat(30)]).unwrap();
        src.execute("INSERT INTO clipboard_groups VALUES('empty','   ',2)",[]).unwrap();
        store.import_ecopaste_at(&root,true).unwrap(); store.import_ecopaste_at(&root,true).unwrap();
        let rows=store.query("all","","",80).unwrap().0; assert_eq!(rows.len(),1);
        assert!(rows[0].top_pinned); assert_eq!(rows[0].use_count,7); assert_eq!(rows[0].group_name,"长".repeat(24));
        assert_eq!(store.list_groups().unwrap().len(),1);
        let own=store.create_group("本地组").unwrap();store.set_item_group(rows[0].id,own).unwrap();
        store.record_item_use(rows[0].id,false).unwrap();store.import_ecopaste_at(&root,true).unwrap();
        let item=store.get_by_id(rows[0].id).unwrap().unwrap();assert_eq!(item.group_id,own);assert_eq!(item.use_count,8);
        assert_eq!(src.query_row("SELECT use_count FROM clipboard_items",[],|r|r.get::<_,i64>(0)).unwrap(),7);
    }

    #[test]
    fn ecopaste_modern_clipboard_db_and_favorite_merge() {
        let store = fixture();
        let package = store.data_dir().join("package");
        let custom = store.data_dir().join("EcoPasteData/prod");
        fs::create_dir_all(package.join("prod")).unwrap();
        fs::create_dir_all(custom.join("db")).unwrap();
        fs::create_dir_all(custom.join("resources/clipboard-images/origin/ab")).unwrap();
        fs::create_dir_all(custom.join("resources/app-icons")).unwrap();
        fs::write(package.join("prod/storage.json"), serde_json::json!({"dataDir":custom}).to_string()).unwrap();
        let image = custom.join("resources/clipboard-images/origin/ab/abcdef.png");
        image::save_buffer(&image,&[1,2,3,255],1,1,image::ColorType::Rgba8).unwrap();
        let icon = custom.join("resources/app-icons/chrome_icon.png");
        fs::copy(&image,&icon).unwrap();
        let src = Connection::open(custom.join("db/clipboard.db")).unwrap();
        src.execute_batch("CREATE TABLE clipboard_apps(id TEXT PRIMARY KEY,name TEXT,icon_file TEXT);
            CREATE TABLE clipboard_items(kind TEXT,sub_kind TEXT,content TEXT,search_text TEXT,summary TEXT,width INTEGER,height INTEGER,is_favorite INTEGER,note TEXT,created_at TEXT,updated_at TEXT,source_app_id TEXT);
            INSERT INTO clipboard_apps VALUES('chrome.exe','Chrome','chrome_icon.png');
            INSERT INTO clipboard_items VALUES('text','','secret','','',0,0,0,'','2025-01-01','2025-01-01','chrome.exe');
            INSERT INTO clipboard_items VALUES('text','','secret','','',0,0,1,'国区ID密码','2025-01-02','2025-01-02','chrome.exe');
            INSERT INTO clipboard_items VALUES('text','html','<b>plain</b>','plain','summary',0,0,0,'','2025-01-03','2025-01-03','chrome.exe');
            INSERT INTO clipboard_items VALUES('image','','abcdef.png','image OCR','',1,1,0,'','2025-01-04','2025-01-04','chrome.exe');
            INSERT INTO clipboard_items VALUES('files','','C:/one.txt' || char(10) || 'C:/two.txt','','',0,0,0,'','2025-01-05','2025-01-05','chrome.exe');
            INSERT INTO clipboard_items VALUES('text','','unknown-source','','',0,0,0,'','2025-01-06','2025-01-06',NULL);
            INSERT INTO clipboard_items VALUES('text','','exe-source','','',0,0,0,'','2025-01-07','2025-01-07','C:/Apps/editor.exe');").unwrap();
        assert_eq!(detect_modern_ecopaste_root_at(&package),Some(custom.clone()));
        let existing = store.upsert_text("secret", "").unwrap();
        store.soft_delete(existing).unwrap();
        assert_eq!(store.import_ecopaste_at(&custom,true).unwrap().total_scanned,7);
        let item = store.get_by_id(existing).unwrap().unwrap();
        assert!(item.pinned);
        assert_eq!(item.note,"国区ID密码");
        assert_eq!(item.source_app,"Chrome");
        assert_eq!(Path::new(&item.source_exe),icon);
        assert_eq!(store.query("all","","国区ID密码",80).unwrap().0[0].id,existing);
        assert_eq!(store.query("all","","plain",80).unwrap().0[0].sub_kind,"html");
        let rich=store.query("all","","plain",80).unwrap().0.remove(0);
        assert_eq!(rich.rich_flags,1);assert_eq!(store.get_rich_payload(rich.id).unwrap().0,b"<b>plain</b>");
        let images = store.query("all","image","",80).unwrap().0;
        assert_eq!(Path::new(&images[0].image_path),image);
        assert_eq!(store.query("all","","unknown-source",80).unwrap().0[0].source_app,"EcoPaste导入");
        assert_eq!(store.query("all","","exe-source",80).unwrap().0[0].source_app,"editor.exe");
        let known = store.upsert_text("unknown-source", "Known app").unwrap();
        assert_eq!(store.import_ecopaste_at(&custom,true).unwrap().imported,0);
        assert_eq!(store.get_by_id(known).unwrap().unwrap().source_app,"Known app");
        assert_eq!(store.total_count(),6);
        assert_eq!(store.query("all","files","",80).unwrap().0[0].content,"C:/one.txt\nC:/two.txt");
    }

    #[test]
    fn legacy_ecopaste_duplicate_preserves_favorite_and_note() {
        let store = fixture();
        let root = store.data_dir().join("legacy");
        fs::create_dir_all(&root).unwrap();
        let src = Connection::open(root.join("EcoPaste.db")).unwrap();
        src.execute_batch("CREATE TABLE history(type TEXT,value TEXT,search TEXT,width INTEGER,height INTEGER,favorite INTEGER,createTime TEXT,note TEXT,subtype TEXT);
            INSERT INTO history VALUES('text','password','',0,0,0,'2025-01-01','','');
            INSERT INTO history VALUES('text','password','',0,0,1,'2025-01-02','旧库备注','');").unwrap();
        store.import_ecopaste_at(&root,false).unwrap();
        let row = &store.query("favorite","","",80).unwrap().0[0];
        assert_eq!(row.note,"旧库备注");
        assert_eq!(store.total_count(),1);
        store.update_note(row.id,"修改后的备注").unwrap();
        assert_eq!(store.query("all","","修改后的",80).unwrap().1,1);
    }

    #[test]
    fn soft_delete_buffer_multi_step_undo_revive_and_purge() {
        let store = fixture();
        let text = store.upsert_text("keep note","test").unwrap();
        store.update_note(text,"备注").unwrap();
        let (img,path,_) = store.upsert_image(&[1,2,3,255],None,1,1,"test").unwrap();
        let thumb = store.get_by_id(img).unwrap().unwrap().thumb_path;
        store.soft_delete(text).unwrap();
        assert_eq!(store.query("all","","keep",80).unwrap().1,0);
        assert!(store.get_by_id(text).unwrap().is_none());
        assert_eq!(store.soft_clear_unpinned().unwrap(),1);
        assert!(path.exists() && Path::new(&thumb).exists());
        assert_eq!(store.undo_last_delete().unwrap(),1);
        assert!(store.get_by_id(img).unwrap().is_some());
        assert!(store.get_by_id(text).unwrap().is_none());
        assert_eq!(store.undo_last_delete().unwrap(),1);
        assert_eq!(store.get_by_id(text).unwrap().unwrap().note,"备注");
        store.toggle_pin(text).unwrap();
        store.soft_delete(text).unwrap();
        assert_eq!(store.upsert_text("keep note","new").unwrap(),text);
        assert!(store.get_by_id(text).unwrap().unwrap().pinned);
        assert_eq!(store.get_by_id(text).unwrap().unwrap().note,"备注");
        store.update_note(img,"图片备注").unwrap();
        store.soft_delete(img).unwrap();
        assert_eq!(store.upsert_image(&[1,2,3,255],None,1,1,"test").unwrap().0,img);
        assert_eq!(store.get_by_id(img).unwrap().unwrap().note,"图片备注");
        store.soft_delete(img).unwrap();
        assert_eq!(store.purge_expired_deleted(0,0).unwrap(),1);
        assert!(!path.exists() && !Path::new(&thumb).exists());
        assert_eq!(store.undo_last_delete().unwrap(),0);
        store.soft_delete(text).unwrap();
        store.conn.lock().unwrap().execute("UPDATE clips SET deleted_at=1 WHERE id=?1",[text]).unwrap();
        assert_eq!(store.undo_last_delete().unwrap(),0);
    }

    #[test]
    fn large_clear_is_never_partially_restored() {
        let store = fixture();
        for n in 0..250 { store.upsert_text(&format!("batch {n}"),"test").unwrap(); }
        assert_eq!(store.soft_clear_unpinned().unwrap(),250);
        assert_eq!(store.purge_expired_deleted(300_000,200).unwrap(),0);
        assert_eq!(store.undo_last_delete().unwrap(),250);
    }

    #[test]
    fn text_sub_kind_and_relative_time_formatting() {
        use chrono::TimeZone;
        for text in ["HTTPS://example.org","ftp://a","file://C:/a","www.example.com"] { assert_eq!(detect_text_sub_kind(text),"url"); }
        for text in ["a+b@example.com","中文@host.cn"] { assert_eq!(detect_text_sub_kind(text),"email"); }
        for text in ["#abc","#abcd","#aabbccdd","rgb(1,2,3)","rgba(1,2,3,0.5)","hsl(120,100%,50%)","hsla(240,100%,50%,50%)"] { assert_eq!(detect_text_sub_kind(text),"color","{text}"); }
        for text in ["#mm9yMfOfjf","http://","www..","a..b@c.com","a@b@c.com","rgb(1,2,3);x","hsl(nan,0%,0%)",r"\\server\share","one\ntwo"] { assert_eq!(detect_text_sub_kind(text),"","{text}"); }
        assert_eq!(crate::content::parse_css_color("hsl(120,100%,50%)"),Some((0,255,0,255)));
        assert_eq!(detect_text_sub_kind(std::env::current_exe().unwrap().to_str().unwrap()),"path");
        let now = Local.with_ymd_and_hms(2026,12,4,12,0,0).unwrap();
        for seconds in 45..=59 { assert_eq!(crate::view_model::format_relative_time_at(now.timestamp_millis()-seconds*1000,now),"刚刚"); }
        assert_eq!(crate::view_model::format_relative_time_at(Local.with_ymd_and_hms(2025,10,12,10,16,0).unwrap().timestamp_millis(),now),"2025-10-12 10:16");
    }

    #[test]
    fn schema_v1_migrates_notes_and_subtypes_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE clips(id INTEGER PRIMARY KEY,kind TEXT,content TEXT,ocr_text TEXT,source_app TEXT,updated_at INTEGER,pinned INTEGER);
            INSERT INTO clips VALUES(1,'text','https://example.org','','test',0,0);
            CREATE INDEX idx_clips_page ON clips(updated_at); PRAGMA user_version=1;").unwrap();
        initialize_search(&conn).unwrap();
        migrate_v03_schema(&conn).unwrap();
        migrate_v04_schema(&conn).unwrap(); initialize_search(&conn).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version",[],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert_eq!(conn.query_row("SELECT sub_kind FROM clips WHERE id=1",[],|r|r.get::<_,String>(0)).unwrap(),"url");
        assert!(conn.query_row("SELECT sql FROM sqlite_master WHERE name='idx_clips_page'",[],|r|r.get::<_,String>(0)).unwrap().contains("deleted_at"));
    }

    #[test]
    fn invalid_optional_global_hotkeys_are_cleared_on_load() {
        let mut store = fixture();
        store.conn.lock().unwrap().execute_batch(
            "INSERT OR REPLACE INTO settings(key,value) VALUES
                ('wake_hotkey','Shift+A'), ('settings_hotkey','Shift+A'), ('pause_hotkey','Shift+A');"
        ).unwrap();
        let mut settings = store.load_settings();
        assert_eq!(settings.wake_hotkey, "Win+V");
        assert!(settings.settings_hotkey.is_empty());
        assert!(settings.pause_hotkey.is_empty());

        settings.pause_hotkey = "Ctrl+Alt+P".into();
        Storage::apply_setting_kv(&mut settings, "pause_hotkey", "Shift+A".into());
        assert!(settings.pause_hotkey.is_empty());

        let cfg = store.data_dir().join("config");
        let mut policy = Storage::machine_policy_map_from_settings(&AppSettings::default());
        for key in ["wake_hotkey", "settings_hotkey", "pause_hotkey"] {
            policy.insert(key.into(), "Shift+A".into());
        }
        crate::secrets::save_authoritative_machine_policy(&cfg, &policy).unwrap();
        store.paths.config_dir = Some(cfg);
        let loaded = store.load_settings();
        assert!(!store.is_policy_untrusted());
        assert_eq!(loaded.wake_hotkey, "Win+V");
        assert!(loaded.settings_hotkey.is_empty());
        assert!(loaded.pause_hotkey.is_empty());
    }

    #[test]
    fn settings_and_pruning_roll_back_on_error() {
        let store = fixture();
        let original = AppSettings::default();
        store.save_settings(&original).unwrap();
        store.conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER reject_setting BEFORE UPDATE ON settings WHEN new.key = 'retention_days'
             BEGIN SELECT RAISE(ABORT, 'test rollback'); END;").unwrap();
        let updated = AppSettings { theme_mode: "light".into(), ..original };
        assert!(store.save_settings(&updated).is_err());
        assert_eq!(store.load_settings().theme_mode, "system");
        let first = store.upsert_text("first", "test").unwrap();
        let second = store.upsert_text("second", "test").unwrap();
        store.conn.lock().unwrap().execute_batch(&format!(
            "UPDATE clips SET updated_at = 0;
             CREATE TRIGGER reject_delete BEFORE DELETE ON clips WHEN old.id = {second}
             BEGIN SELECT RAISE(ABORT, 'test rollback'); END;")).unwrap();
        assert!(store.prune_history(0, 1).is_err());
        assert!(store.get_by_id(first).unwrap().is_some());
        assert!(store.get_by_id(second).unwrap().is_some());
    }

    #[test]
    fn literal_and_unicode_search() {
        let store = fixture();
        store.upsert_text("100% user_id ÉCOLE ＡＢＣД ЖУК İSTANBUL", "Editor").unwrap();
        store.upsert_text("1000 userXid unrelated", "Other").unwrap();
        for needle in ["%", "_", "100%", "user_id", "école", "ａｂｃ", "жук", "é", "ЖУ", "İS", "İSTANBUL"] {
            let (_, count) = store.query("all", "", needle, 80).unwrap();
            assert_eq!(count, 1, "{needle}");
        }
        let id = store.upsert_text("literal \"quoted\" OR NOT", "source").unwrap();
        assert_eq!(store.query("all", "", "\"quoted\"", 80).unwrap().0[0].id, id);
    }

    #[test]
    fn fts_triggers_rebuild_and_paging() {
        let store = fixture();
        let id = store.upsert_text("old phrase", "Origin").unwrap();
        store.update_ocr_text(id, "needle OCR").unwrap();
        assert_eq!(store.query("all", "", "needle", 80).unwrap().1, 1);
        store.update_ocr_text(id, "replacement").unwrap();
        assert_eq!(store.query("all", "", "needle", 80).unwrap().1, 0);
        store.delete(id).unwrap();
        assert_eq!(store.query("all", "", "old phrase", 80).unwrap().1, 0);
        for n in 0..85 { store.upsert_text(&format!("entry {n}"), "test").unwrap(); }
        assert_eq!(store.query("all", "", "", 80).unwrap().0.len(), 80);
        assert_eq!(store.query("all", "", "", 160).unwrap().0.len(), 85);
        let conn = store.conn.lock().unwrap();
        conn.execute_batch("DROP TRIGGER clips_ai; DROP TRIGGER clips_ad; DROP TRIGGER clips_au;
            DROP TABLE clips_fts; DROP INDEX idx_clips_page; DROP INDEX idx_clips_kind_page;
            DROP INDEX idx_clips_pinned_page; PRAGMA user_version = 0;").unwrap();
        initialize_search(&conn).unwrap();
        migrate_v03_schema(&conn).unwrap();
        migrate_v04_schema(&conn).unwrap();
        initialize_search(&conn).unwrap();
        migrate_v03_schema(&conn).unwrap();
        migrate_v04_schema(&conn).unwrap();
        drop(conn);
        assert_eq!(store.query("all", "", "entry", 160).unwrap().1, 85);
    }

    #[test]
    fn long_search_returns_bounded_context() {
        let store = fixture();
        let body = format!("{}Needle{}", "甲".repeat(3000), "乙".repeat(1994));
        store.upsert_text(&body, "OnlySourceApp").unwrap();
        let (id, _, _) = store.upsert_image(&[1,2,3,255], None, 1, 1, "OnlySourceApp").unwrap();
        store.update_ocr_text(id, &format!("{}Needle{}", "前".repeat(800), "后".repeat(194))).unwrap();
        let rows = store.query("all", "", "needle", 80).unwrap().0;
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert!(row.content.is_empty());
            assert!(row.match_source.chars().count() <= 102);
            let (before, hit, after) = crate::view_model::extract_match_snippet(&row.match_source, "", "needle").unwrap();
            assert_eq!(hit, "Needle");
            assert!(!before.is_empty() && !after.is_empty());
        }
        assert_eq!(match_range_icase("xİSTANBUL", "i̇stanbul"), Some((1, 10)));
        assert!(store.query("all", "", "OnlySourceApp", 80).unwrap().0.iter().all(|r| r.match_source.is_empty()));
        assert!(store.query("all", "", "", 80).unwrap().0.iter().all(|r| r.match_source.is_empty()));
    }

    #[test]
    fn list_does_not_load_large_body() {
        let store = fixture();
        let body = "large body ".repeat(200_000);
        let id = store.upsert_text(&body, "test").unwrap();
        let rows = store.query("all", "", "", 80).unwrap().0;
        assert!(rows[0].content.is_empty());
        assert_eq!(store.get_by_id(id).unwrap().unwrap().content, body);
    }

    #[test]
    fn image_repair_and_file_thumbnail_cleanup() {
        let store = fixture();
        let (id, path, _) = store.upsert_image(&[1,2,3,255], None, 1, 1, "test").unwrap();
        let thumb = store.get_by_id(id).unwrap().unwrap().thumb_path;
        fs::remove_file(&path).unwrap();
        fs::remove_file(&thumb).unwrap();
        assert_eq!(store.upsert_image(&[1,2,3,255], None, 1, 1, "test").unwrap().0, id);
        assert!(path.is_file() && Path::new(&thumb).is_file());
        let file_id = store.upsert_files(&[path.to_string_lossy().into_owned()], "test").unwrap();
        let file_thumb = store.ensure_thumb_for_item(&store.get_by_id(file_id).unwrap().unwrap()).unwrap();
        assert!(file_thumb.is_file());
        store.clear_unpinned().unwrap();
        assert!(!file_thumb.exists());
    }

    #[test]
    fn ecopaste_nested_and_legacy_data_directories() {
        let store = fixture();
        let config_dir = store.data_dir().join("eco-config");
        let custom_dir = store.data_dir().join("自定义😀");
        fs::create_dir_all(&config_dir).unwrap();
        fs::create_dir_all(&custom_dir).unwrap();
        fs::write(custom_dir.join("EcoPaste.db"), []).unwrap();
        for config in [
            serde_json::json!({"globalStore": {"env": {"saveDataDir": custom_dir}}}),
            serde_json::json!({"saveDataDir": custom_dir}),
        ] {
            fs::write(config_dir.join(".store.json"), config.to_string()).unwrap();
            assert_eq!(detect_ecopaste_data_dir_at(&config_dir), Some(custom_dir.clone()));
        }
        fs::write(config_dir.join(".store.json"), "invalid json").unwrap();
        assert_eq!(detect_ecopaste_data_dir_at(&config_dir), None);
        fs::write(config_dir.join("EcoPaste.db"), []).unwrap();
        assert_eq!(detect_ecopaste_data_dir_at(&config_dir), Some(config_dir));
    }

    #[test]
    fn json_surrogates_and_timestamp_formats() {
        assert_eq!(parse_json_string_array(r#"["C:\\emoji\\\ud83d\ude00.png"]"#), vec!["C:\\emoji\\😀.png"]);
        assert_eq!(extract_json_string_field(r#"{"saveDataDir":"D:\\\ud83d\ude00"}"#, "saveDataDir"), Some("D:\\😀".into()));
        assert!(parse_json_string_array(r#"["\ud83d"]"#).is_empty());
        assert_eq!(parse_ecopaste_time("1700000000"), 1700000000000);
        assert_eq!(parse_ecopaste_time("1700000000123"), 1700000000123);
        assert_eq!(parse_ecopaste_time("2023-11-14T22:13:20.123Z"), 1700000000123);
        assert_eq!(parse_ecopaste_time("2023-11-14 22:13:20.123") - parse_ecopaste_time("2023-11-14 22:13:20"), 123);
    }

    #[test]
    fn cjk_search_preserves_history_across_reopen() {
        let store = fixture();
        let root = store.data_dir();
        let (id, _, _) = store.upsert_image(&[1,2,3,255], None, 1, 1, "PixPin.exe").unwrap();
        let raw = "晚 夏 小 梦 一 《 姐 姐 ， Failed to fetch 第 1 章 오늘 날씨가 좋다";
        store.update_ocr_text(id, raw).unwrap();
        drop(store);
        let store = Storage::open_at(root).unwrap();
        for kw in ["晚夏小梦", "姐姐", "晚 夏", "姐姐， failed"] {
            let (rows, count) = store.query("all", "image", kw, 80).unwrap();
            assert_eq!(count, 1);
            assert!(rows[0].match_source.to_lowercase().contains(kw));
        }
        for kw in ["第1章", "오늘날씨가", "晚梦"] {
            assert_eq!(store.query("all", "", kw, 80).unwrap().1, 0);
        }
        assert_eq!(store.get_by_id(id).unwrap().unwrap().ocr_text, raw);
    }

    #[test]
    fn missing_fts_objects_rebuild_without_downgrading_schema() {
        let store = fixture();
        let id = store.upsert_text("before", "test").unwrap();
        for object in ["TRIGGER clips_ai", "TRIGGER clips_ad", "TRIGGER clips_au", "TABLE clips_fts"] {
            let conn = store.conn.lock().unwrap();
            conn.execute_batch(&format!("PRAGMA user_version=9; DROP {object}")).unwrap();
            assert!(!search_complete(&conn).unwrap());
            initialize_search(&conn).unwrap();
            assert!(search_complete(&conn).unwrap());
            assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 9);
            drop(conn);
            store.update_note(id, "restored needle").unwrap();
            assert_eq!(store.query("all", "", "needle", 5).unwrap().1, 1);
            store.update_note(id, "").unwrap();
            assert_eq!(store.query("all", "", "needle", 5).unwrap().1, 0);
        }
    }

    #[test]
    fn recover_interrupted_swap_with_missing_or_partial_root() {
        for partial in [false, true] {
            let store = fixture();
            let root = store.data_dir();
            store.upsert_text("kept", "test").unwrap();
            drop(store);
            fs::rename(&root, previous_dir(&root)).unwrap();
            if partial { fs::create_dir(&root).unwrap(); }
            let store = Storage::open_at(root.clone()).unwrap();
            assert_eq!(store.query("all", "", "kept", 5).unwrap().1, 1);
            assert!(!previous_dir(&root).exists());
        }
    }

    #[test]
    fn unavailable_custom_root_never_writes_default_database_or_pointer() {
        let base = fixture().data_dir().join("bootstrap");
        fs::create_dir(&base).unwrap();
        let path = base.join("offline");
        let pointer = base.join("data_root.txt");
        fs::write(&pointer, path.to_string_lossy().as_bytes()).unwrap();
        let store = Storage::open_bootstrap(&base).unwrap();
        let temp = store.data_dir();
        assert!(store.is_degraded_fallback());
        assert!(store.startup_warning().unwrap().contains("临时保护模式"));
        store.upsert_text("only temporary", "test").unwrap();
        assert!(!base.join("litepaste.db").exists() && !path.exists());
        assert_eq!(fs::read_to_string(pointer).unwrap(), path.to_string_lossy());
        drop(store);
        assert!(temp.starts_with(std::env::temp_dir()));
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn damaged_database_is_preserved_and_replaced_once() {
        let root = fixture().data_dir();
        let db = root.join("litepaste.db");
        for suffix in ["", "-wal", "-shm"] {
            fs::write(root.join(format!("litepaste.db{suffix}")), b"not sqlite").unwrap();
        }
        let store = Storage::open_at(root.clone()).unwrap();
        let warning = store.startup_warning().unwrap();
        let name = fs::read_dir(&root).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|s| s.starts_with("litepaste.db.corrupt-") && s.ends_with(|ch: char| ch.is_ascii_digit())).unwrap();
        assert!(warning.contains(&name));
        for suffix in ["", "-wal", "-shm"] {
            assert_eq!(fs::read(root.join(format!("{name}{suffix}"))).unwrap(), b"not sqlite");
        }
        assert!(db.is_file());
        store.upsert_text("healthy", "test").unwrap();
        drop(store);
        let reopened = Storage::open_at(root).unwrap();
        assert!(reopened.startup_warning().is_none());
        assert_eq!(reopened.total_count(), 1);
    }

    #[test]
    fn schema_error_does_not_quarantine_healthy_database() {
        let root = fixture().data_dir().join("bad-schema");
        fs::create_dir(&root).unwrap();
        let db = root.join("litepaste.db");
        Connection::open(&db).unwrap().execute_batch("CREATE TABLE clips(id INTEGER PRIMARY KEY)").unwrap();
        assert!(Storage::open_at(root.clone()).is_err());
        assert!(db.is_file());
        assert!(!fs::read_dir(root).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains(".corrupt-")));
    }

    #[test]
    fn batch_cleanup_preserves_case_aliased_cross_references() {
        let store = fixture();
        let (first, path, _) = store.upsert_image(&[31, 19, 77, 255], None, 1, 1, "test").unwrap();
        let second = store.upsert_text("keep", "test").unwrap();
        let alias = Path::new("images").join(path.file_name().unwrap()).to_string_lossy().to_uppercase();
        store.conn.lock().unwrap().execute("UPDATE clips SET thumb_path=?1 WHERE id=?2", params![alias,second]).unwrap();
        store.soft_delete(first).unwrap();
        assert_eq!(store.purge_expired_deleted(0, 0).unwrap(), 1);
        assert!(path.is_file());
        store.soft_delete(second).unwrap();
        assert_eq!(store.purge_expired_deleted(0, 0).unwrap(), 1);
        assert!(!path.exists());
    }

    #[test]
    fn tombstones_reject_capture_import_and_stale_cleanup() {
        let store = fixture();
        let pixels = [17, 30, 21, 255];
        let (id, path, _) = store.upsert_image(&pixels, None, 1, 1, "Paint").unwrap();
        let item = store.get_by_id(id).unwrap().unwrap();
        let root = store.data_dir().join("eco");
        fs::create_dir_all(root.join("images")).unwrap();
        fs::copy(&path, root.join("images/a.png")).unwrap();
        Connection::open(root.join("EcoPaste.db")).unwrap().execute_batch(
            "CREATE TABLE history(type,value,search,width,height,favorite,createTime);
             INSERT INTO history VALUES('image','a.png','old OCR',1,1,1,'2025-01-01');").unwrap();
        store.conn.lock().unwrap().execute("UPDATE clips SET deleted_at=1,is_sensitive=1 WHERE id=?1", [id]).unwrap();
        assert!(matches!(store.upsert_image_snapshot(&pixels, None, 1, 1, &item.hash, "test", "",
            SourceTrust::Authoritative).unwrap(), UpsertImageOutcome::AbsorbedSilent { .. }));
        assert_eq!(store.import_ecopaste_at(&root, false).unwrap().skipped, 1);
        assert!(store.get_by_id(id).unwrap().is_none());
        let generation = store.generation();
        store.generation.fetch_add(1, Ordering::AcqRel);
        assert!(store.ensure_thumb_at_generation(&item, generation).is_none());
        let _files = store.file_gate.lock().unwrap();
        let conn = store.conn.lock().unwrap();
        let mut refs = ImageReferences::load(&conn, &store.data_dir()).unwrap();
        assert!(store.erase_tombstone(&conn, &mut refs, id, &item.image_path, &item.thumb_path, generation).is_err());
        assert!(store.erase_tombstone(&conn, &mut refs, id, &item.image_path, "", store.generation()).is_err());
        assert!(path.is_file() && Path::new(&item.thumb_path).is_file());
        assert_eq!(conn.query_row("SELECT count(*) FROM clips WHERE deleted_at=1 AND pinned=0 AND ocr_text=''", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
    }

    #[test]
    fn ecopaste_commit_controls_trust_and_secret_policy() {
        let store = fixture();
        let cfg = store.paths.config_dir.as_deref().unwrap();
        let root = store.data_dir().join("eco");
        fs::create_dir(&root).unwrap();
        Connection::open(root.join("EcoPaste.db")).unwrap().execute_batch(
            "CREATE TABLE history(type,value,search,width,height,favorite,createTime);
             INSERT INTO history VALUES('text','Bearer 123456789012345678901234','',0,0,0,'2025-01-01'),
             ('text','public','',0,0,0,'2025-01-02');").unwrap();
        store.conn.lock().unwrap().execute_batch("CREATE TRIGGER block BEFORE INSERT ON clips BEGIN SELECT RAISE(ABORT,'reject'); END;").unwrap();
        assert!(store.import_ecopaste_at(&root, false).is_err());
        assert!(!cfg.join(TRUSTED_ECOPASTE_ROOTS_FILE).exists());
        assert!(!Storage::known_local_ecopaste_roots(Some(cfg)).contains(&root.canonicalize().unwrap()));
        store.conn.lock().unwrap().execute_batch("DROP TRIGGER block").unwrap();
        store.save_settings(&AppSettings { secret_policy: "skip".into(), ..Default::default() }).unwrap();
        assert_eq!(store.import_ecopaste_at(&root, false).unwrap().imported, 1);
        assert!(Storage::load_persisted_ecopaste_roots(cfg).contains(&root.canonicalize().unwrap()));
        assert_eq!(store.query("all", "", "Bearer", 10).unwrap().1, 0);
        store.save_settings(&AppSettings::default()).unwrap();
        assert_eq!(store.import_ecopaste_at(&root, false).unwrap().imported, 1);
        assert!(!store.query("all", "", "Bearer", 10).unwrap().0[0].is_sensitive);
    }

    #[test]
    fn injected_pause_and_paths_are_instance_local() {
        let other = fixture();
        let root = other.data_dir().join("isolated");
        let pause = Arc::new(PauseState::default());
        let store = Storage::open_with_env(StoragePaths {
            bootstrap: root.join("boot"), config_dir: Some(root.join("cfg")),
        }, pause.clone()).unwrap();
        assert_eq!(store.data_dir(), root.join("boot"));
        assert!(!store.is_custom_data_dir());
        let capture = |s: &Storage| s.upsert_text_full_at_generation("ok", "test", "", None, None, false, Some(s.generation()));
        pause.capture_paused.store(true, Ordering::Release);
        assert!(capture(&store).is_err());
        assert!(capture(&other).is_ok());
        pause.capture_paused.store(false, Ordering::Release);
        let id = capture(&store).unwrap().unwrap();
        store.soft_delete(id).unwrap();
        pause.maintenance_paused.store(true, Ordering::Release);
        assert_eq!(store.purge_expired_deleted(0, 0).unwrap(), 0);
        pause.maintenance_paused.store(false, Ordering::Release);
        assert_eq!(store.purge_expired_deleted(0, 0).unwrap(), 1);
    }

    #[test]
    fn search_stream_matches_lowercase_and_ocr_contract() {
        for text in ["", "ABABaBC", "İstanbul", "ΟΣ", "中 文 ， 字aBC", "内  容", "🙂💫aＢ"] {
            for key in ["", "abaBC", "I", "ος", "中文，字", "内容", "文 ，", "🙂", "ABC"] {
                let needle = SearchNeedle::new(key);
                let expected = text.to_lowercase().contains(&key.to_lowercase());
                assert_eq!(needle.matches(text, false), expected);
                assert_eq!(needle.matches(text, true), expected || (key.chars().any(is_cjk_script)
                    && normalize_cjk_ocr_spaces(text).to_lowercase().contains(&key.to_lowercase())));
            }
        }
    }

    #[test]
    fn privacy_settings_roundtrip_and_normalize_invalid_badges() {
        let store = fixture();
        let mut settings = store.load_settings();
        assert_eq!(settings.shortcut_badges, "hide");
        assert!(settings.mask_with_note && !settings.prevent_capture);
        assert_eq!(settings.secret_policy, "off");
        Storage::apply_setting_kv(&mut settings, "secret_policy", "mask".into());
        assert_eq!(settings.secret_policy, "off");
        settings.mask_with_note = false;
        settings.prevent_capture = true;
        for mode in ["hide", "hold_ctrl", "always"] {
            settings.shortcut_badges = mode.into();
            store.save_settings(&settings).unwrap();
            let loaded = store.load_settings();
            assert_eq!(loaded.shortcut_badges, mode);
            assert!(!loaded.mask_with_note && loaded.prevent_capture);
        }
        settings.shortcut_badges = "unknown".into();
        store.save_settings(&settings).unwrap();
        let root = store.data_dir();
        drop(store);
        let reopened = Storage::open_at(root).unwrap();
        let loaded = reopened.load_settings();
        assert_eq!(loaded.shortcut_badges, "hide");
        assert!(!loaded.mask_with_note && loaded.prevent_capture);
        assert_eq!(reopened.conn.lock().unwrap().query_row(
            "SELECT value FROM settings WHERE key='shortcut_badges'", [], |r| r.get::<_,String>(0),
        ).unwrap(), "hide");
        let mut invalid = loaded;
        Storage::apply_setting_kv(&mut invalid, "shortcut_badges", "show".into());
        Storage::apply_setting_kv(&mut invalid, "mask_with_note", "0".into());
        Storage::apply_setting_kv(&mut invalid, "prevent_capture", "unexpected".into());
        assert_eq!(invalid.shortcut_badges, "hide");
        assert!(!invalid.mask_with_note && !invalid.prevent_capture);
    }

    #[test]
    fn manual_mask_survives_dedup_restart_and_rejects_stale_changes() {
        let store = fixture();
        let id = store.upsert_text("1925438", "test").unwrap();
        store.set_item_sensitive(id, true).unwrap();
        assert_eq!(store.upsert_text_full("1925438", "another", "", Some(b"<p>1925438</p>"), None, false).unwrap(), id);
        let root = store.data_dir();
        drop(store);
        let store = Storage::open_at(root).unwrap();
        assert!(store.get_by_id(id).unwrap().unwrap().is_sensitive);
        assert!(store.set_item_sensitive_at_generation(id, false, store.generation() + 1).is_err());
        store.pause.maintenance_paused.store(true, Ordering::Release);
        assert!(store.set_item_sensitive(id, false).is_err());
        store.pause.maintenance_paused.store(false, Ordering::Release);
        assert!(store.get_by_id(id).unwrap().unwrap().is_sensitive);
        store.set_item_sensitive(id, false).unwrap();
        assert!(!store.get_by_id(id).unwrap().unwrap().is_sensitive);
        store.soft_delete(id).unwrap();
        assert!(store.set_item_sensitive(id, true).is_err());
    }

    #[test]
    fn masked_image_reveal_and_duplicate_repair_do_not_cache_or_queue_ocr() {
        let store = fixture();
        let generation = store.generation();
        let pixels = [15, 20, 30, 255].repeat(720 * 200);
        let copy = || store.upsert_image(&pixels, None, 720, 200, "test").unwrap();
        let (id, original, _) = copy();
        let stale = store.get_by_id(id).unwrap().unwrap();
        let thumbnail = Path::new(&stale.thumb_path);
        let decoded = decode_image_bounded(&original).unwrap();
        assert!(thumbnail.is_file());
        store.set_item_sensitive(id, true).unwrap();
        assert!(!thumbnail.exists() && original.is_file());
        assert!(store.ensure_thumb_for_item(&stale).is_none());
        // 模拟缩略图刚解码、遮罩已生效、旧任务才尝试提交的顺序。
        assert!(store.cache_thumbnail(&stale, generation, &original, &decoded).is_none());
        for repair in [false, true] {
            if repair { fs::remove_file(&original).unwrap(); }
            let (again, path, needs_ocr) = copy();
            assert_eq!(again, id);
            assert!(path.is_file() && !needs_ocr);
            let masked = store.get_by_id(id).unwrap().unwrap();
            assert!(masked.is_sensitive && masked.thumb_path.is_empty());
            assert!(store.ensure_thumb_for_item(&masked).is_none());
            assert!(store.reveal_thumb_at_generation(&masked, generation + 1).is_none());
            let revealed = store.reveal_thumb_at_generation(&masked, generation).unwrap();
            assert_eq!(revealed.dimensions(), (360, 100));
            assert_eq!(fs::read_dir(store.data_dir().join("images")).unwrap().count(), 1);
        }
        let masked = store.get_by_id(id).unwrap().unwrap();
        store.set_item_sensitive(id, false).unwrap();
        assert!(store.reveal_thumb_at_generation(&masked, generation).is_none());
        let normal = store.get_by_id(id).unwrap().unwrap();
        assert!(store.ensure_thumb_for_item(&normal).unwrap().is_file());
    }

    #[test]
    fn masking_a_file_keeps_the_source_and_ignores_forged_thumbnail_paths() {
        let store = fixture();
        let source = store.data_dir().join("private.png");
        image::RgbaImage::new(32, 32).save(&source).unwrap();
        let copy = || store.upsert_files(&[source.to_string_lossy().into_owned()], "test").unwrap();
        let id = copy();
        let thumb = store.ensure_thumb_for_item(&store.get_by_id(id).unwrap().unwrap()).unwrap();
        store.set_item_sensitive(id, true).unwrap();
        let masked = store.get_by_id(copy()).unwrap().unwrap();
        assert!(masked.is_sensitive && masked.thumb_path.is_empty());
        assert_eq!(store.reveal_thumb_at_generation(&masked, store.generation()).unwrap().dimensions(), (32, 32));
        assert!(!thumb.exists() && source.is_file());
        let (other, original, _) = store.upsert_image(&[4, 3, 2, 255], None, 1, 1, "test").unwrap();
        let shared = PathBuf::from(store.get_by_id(other).unwrap().unwrap().thumb_path);
        let foreign = store.data_dir().join(format!("{}_thumb.png", "f".repeat(64)));
        fs::write(&foreign, b"private").unwrap();
        for path in [original, shared, foreign] {
            store.conn.lock().unwrap().execute(
                "UPDATE clips SET thumb_path=?1 WHERE id=?2", params![path.to_string_lossy(), id],
            ).unwrap();
            store.set_item_sensitive(id, true).unwrap();
            assert!(path.is_file());
            assert!(store.get_by_id(id).unwrap().unwrap().thumb_path.is_empty());
        }
    }

    #[test]
    fn locked_cache_retries_after_restart_without_unmasking() {
        use std::os::windows::fs::OpenOptionsExt;
        let store = fixture();
        let (id, original, _) = store.upsert_image(&[4, 5, 6, 255], None, 1, 1, "test").unwrap();
        let row = store.get_by_id(id).unwrap().unwrap();
        let guard = fs::OpenOptions::new().read(true).share_mode(1).open(&row.thumb_path).unwrap();
        assert!(store.set_item_sensitive(id, true).is_err());
        assert!(store.get_by_id(id).unwrap().unwrap().is_sensitive);
        assert!(store.ensure_thumb_for_item(&row).is_none());
        let root = store.data_dir();
        drop(guard);
        drop(store);
        let store = Storage::open_at(root).unwrap();
        let masked = store.get_by_id(id).unwrap().unwrap();
        assert!(masked.is_sensitive && masked.thumb_path.is_empty());
        assert!(original.is_file() && !Path::new(&row.thumb_path).exists());
    }

    #[test]
    fn masked_image_ignores_late_automatic_ocr_and_new_secret_ocr_removes_cache() {
        let store = fixture();
        let (id, original, _) = store.upsert_image(&[2, 3, 4, 255], None, 1, 1, "test").unwrap();
        let thumb = store.get_by_id(id).unwrap().unwrap().thumb_path;
        let write = |policy, manual, sensitive| {
            let mut text = "late OCR".to_owned();
            store.store_ocr_result_classified(id, &mut text, store.generation(), policy, manual, sensitive).unwrap()
        };
        assert!(!write("mask", false, true));
        assert!(!Path::new(&thumb).exists());
        let masked = store.get_by_id(id).unwrap().unwrap();
        assert!(masked.is_sensitive && masked.thumb_path.is_empty());
        assert_eq!(masked.ocr_text, "late OCR");
        store.update_ocr_text(id, "manual").unwrap();
        assert!(!write("off", false, false));
        assert!(!write("skip", false, true));
        assert_eq!(store.get_by_id(id).unwrap().unwrap().ocr_text, "manual");
        assert!(original.is_file());
        store.set_item_sensitive(id, false).unwrap();
        let thumb = store.ensure_thumb_for_item(&store.get_by_id(id).unwrap().unwrap()).unwrap();
        assert!(!write("skip", true, true));
        assert!(!thumb.exists() && original.is_file());
        let masked = store.get_by_id(id).unwrap().unwrap();
        assert!(masked.is_sensitive && masked.ocr_text.is_empty() && masked.thumb_path.is_empty());
    }

    #[test]
    fn automatic_sensitive_ocr_respects_skip_and_manual_exceptions() {
        let store = fixture();
        let secret = "Bearer 123456789012345678901234";
        // 1. 未收藏且无备注的新截图在 skip 策略下被自动 OCR 检出敏感凭据时，记录与托管图片文件一并彻底清除
        let (auto_id, auto_img, _) = store.upsert_image(&[2,4,6,255], None, 1, 1, "test").unwrap();
        let auto_thumb = PathBuf::from(store.get_by_id(auto_id).unwrap().unwrap().thumb_path);
        assert!(auto_img.is_file() && auto_thumb.is_file());
        let mut text = secret.to_owned();
        assert!(store.store_ocr_result(auto_id, &mut text, store.generation(), "skip", false).unwrap());
        assert!(text.is_empty());
        assert!(store.get_by_id(auto_id).unwrap().is_none());
        assert!(!auto_img.exists() && !auto_thumb.exists());
        assert_eq!(store.query("all", "", "Bearer", 5).unwrap().1, 0);

        // 1b. 若敏感原图文件被外部句柄独占锁定（禁止 FILE_SHARE_DELETE），必须返回明确错误并保留墓碑以便解锁后重试物理擦除
        {
            use std::os::windows::fs::OpenOptionsExt;
            let (locked_id, locked_img, _) = store.upsert_image(&[14,16,18,255], None, 1, 1, "test").unwrap();
            let locked_thumb = PathBuf::from(store.get_by_id(locked_id).unwrap().unwrap().thumb_path);
            let guard = fs::OpenOptions::new().read(true).share_mode(1).open(&locked_img).unwrap();
            let mut locked_text = secret.to_owned();
            assert!(store.store_ocr_result(locked_id, &mut locked_text, store.generation(), "skip", false).is_err());
            assert!(locked_text.is_empty());
            assert!(store.get_by_id(locked_id).unwrap().is_none());
            assert!(!store.can_undo_delete());
            assert!(locked_img.exists());
            // 句柄未释放前导出备份也绝不能把待擦除的敏感原图打包进归档，且 purge 仍保留墓碑记录
            let tombstone_backup = store.data_dir().parent().unwrap().join("no-tombstone-leak.zip");
            crate::backup::export(&store, &tombstone_backup, zeroize::Zeroizing::new(String::new())).unwrap();
            let zip_check = zip::ZipArchive::new(fs::File::open(&tombstone_backup).unwrap()).unwrap();
            assert!(!zip_check.file_names().any(|n| n.starts_with("images/")), "待擦除敏感截图墓碑绝不能进入导出备份包");
            drop(zip_check);
            let _ = fs::remove_file(&tombstone_backup);
            assert_eq!(store.purge_expired_deleted(300_000, 200).unwrap(), 0);
            drop(guard);
            // 句柄释放后重试 purge，物理敏感文件与墓碑行均被彻底擦除
            assert_eq!(store.purge_expired_deleted(300_000, 200).unwrap(), 1);
            assert!(!locked_img.exists() && !locked_thumb.exists());
        }

        // 2. 用户手动触发重识、或记录已被收藏/添加备注时，不误删记录并强制标记为敏感遮罩
        let (id, _, _) = store.upsert_image(&[8,10,12,255], None, 1, 1, "test").unwrap();
        let write = |manual| {
            let mut text = secret.to_owned();
            let purged = store.store_ocr_result(id, &mut text, store.generation(), "skip", manual).unwrap();
            assert!(!purged);
            let row = store.get_by_id(id).unwrap().unwrap();
            assert!(row.is_sensitive && row.ocr_text.is_empty() && Path::new(&row.image_path).is_file());
            assert_eq!(store.query("all", "", "Bearer", 5).unwrap().1, 0);
            text
        };
        assert_eq!(write(true), secret);
        assert!(store.get_by_id(id).unwrap().unwrap().is_sensitive);
        store.toggle_pin(id).unwrap();
        assert_eq!(write(false), secret);
        store.toggle_pin(id).unwrap();
        store.toggle_top_pin(id).unwrap();
        assert_eq!(write(false), secret);
        store.toggle_top_pin(id).unwrap();
        store.set_item_group(id, store.create_group("保存").unwrap()).unwrap();
        assert_eq!(write(false), secret);
        store.set_item_group(id, 0).unwrap();
        store.update_note(id, "keep").unwrap();
        assert_eq!(write(false), secret);
    }

    #[test]
    fn write_denied_custom_database_stays_untouched() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = fixture().data_dir();
        let base = root.parent().unwrap();
        fs::write(base.join("data_root.txt"), root.to_string_lossy().as_bytes()).unwrap();
        let db = root.join("litepaste.db");
        let handle = fs::OpenOptions::new().read(true).share_mode(1).open(&db).unwrap();
        assert!(Storage::resolve_data_root(base).is_none());
        assert!(!base.join("litepaste.db").exists());
        drop(handle);
        assert_eq!(Storage::resolve_data_root(base), Some(root.clone()));
    }

    #[test]
    fn legacy_binding_requires_a_saved_local_endpoint() {
        let store = fixture();
        assert_eq!(store.legacy_vision_origin(), None);
        let settings = AppSettings { ocr_vision_url: "https://API.Example.com/v1".into(), ..Default::default() };
        store.save_settings(&settings).unwrap();
        assert_eq!(store.legacy_vision_origin().as_deref(), Some("https://api.example.com:443"));
    }

    #[test]
    fn thumb_guard_handles_truncation_soft_delete_and_maintenance() {
        let store = fixture();
        let root = store.data_dir();
        let img_path = root.join("pic.png");
        image::RgbaImage::from_pixel(4, 4, image::Rgba([20, 40, 60, 255])).save(&img_path).unwrap();
        let long_tail = format!("{}\n{}", img_path.to_string_lossy(), "a".repeat(33_000));
        let id = store.upsert_files(&[long_tail], "test").unwrap();
        let mut truncated = store.query("all", "files", "", 10).unwrap().0.remove(0);
        assert_eq!(truncated.content.chars().count(), 32768);
        let full = store.get_by_id(id).unwrap().unwrap();
        assert!(thumb_content_matches(&truncated, &full));
        store.pause.maintenance_paused.store(true, Ordering::Release);
        assert!(store.ensure_thumb_at_generation(&full, store.generation()).is_none());
        store.pause.maintenance_paused.store(false, Ordering::Release);
        let single_id = store.upsert_files(&[img_path.to_string_lossy().into_owned()], "test").unwrap();
        let single = store.get_by_id(single_id).unwrap().unwrap();
        let stale_gen = store.generation();
        store.generation.fetch_add(1, Ordering::AcqRel);
        assert!(store.ensure_thumb_at_generation(&single, stale_gen).is_none());
        assert!(store.get_by_id(single_id).unwrap().unwrap().thumb_path.is_empty());
        store.soft_delete(single_id).unwrap();
        assert!(store.ensure_thumb_at_generation(&single, store.generation()).is_none());
        truncated.kind = "text".into();
        assert!(!thumb_content_matches(&truncated, &full));
    }

    #[test]
    fn ecopaste_import_guards_state_and_rolls_back_staged_images() {
        let store = fixture();
        let cfg = store.paths.config_dir.as_deref().unwrap();
        let eco = store.data_dir().join("eco");
        let tmp = eco.join("ClipboardTmp");
        fs::create_dir_all(&tmp).unwrap();
        let src_img = tmp.join("shot.png");
        image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 80, 120, 255])).save(&src_img).unwrap();
        let val = serde_json::to_string(&[src_img.to_string_lossy()]).unwrap();
        Connection::open(eco.join("EcoPaste.db")).unwrap().execute_batch(&format!(
            "CREATE TABLE history(type,value,search,width,height,favorite,createTime);
             INSERT INTO history VALUES('files','{}','',0,0,0,'2025-01-01');",
            val.replace('\'', "''")
        )).unwrap();
        store.pause.maintenance_paused.store(true, Ordering::Release);
        assert!(store.import_ecopaste_at(&eco, false).is_err());
        store.pause.maintenance_paused.store(false, Ordering::Release);
        store.set_degraded_for_test(true);
        assert!(store.import_ecopaste_at(&eco, false).is_err());
        store.set_degraded_for_test(false);
        store.conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER abort_eco BEFORE INSERT ON clips BEGIN SELECT RAISE(ABORT,'boom'); END;"
        ).unwrap();
        assert!(store.import_ecopaste_at(&eco, false).is_err());
        assert!(fs::read_dir(store.data_dir().join("images")).unwrap().next().is_none());
        assert!(!cfg.join(TRUSTED_ECOPASTE_ROOTS_FILE).exists());
    }

    #[test]
    fn prune_and_purge_defer_locked_files_and_preserve_external_images() {
        use std::os::windows::fs::OpenOptionsExt;
        let store = fixture();
        let (locked_id, locked_img, _) = store.upsert_image(&[9, 18, 27, 255], None, 1, 1, "test").unwrap();
        let locked_thumb = PathBuf::from(store.get_by_id(locked_id).unwrap().unwrap().thumb_path);
        let ext_img = store.data_dir().join("external.png");
        fs::copy(&locked_img, &ext_img).unwrap();
        let ext_id = {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO clips(kind,content,preview,hash,image_path,created_at,updated_at) VALUES('image',?1,'ext','ext_hash',?1,0,0)",
                [ext_img.to_string_lossy().as_ref()],
            ).unwrap();
            conn.last_insert_rowid()
        };
        store.conn.lock().unwrap().execute("UPDATE clips SET updated_at=0 WHERE id=?1", [locked_id]).unwrap();
        let guard = fs::OpenOptions::new().read(true).share_mode(1).open(&locked_img).unwrap();
        store.prune_history(0, 1).unwrap();
        assert!(store.get_by_id(locked_id).unwrap().is_none());
        assert!(store.get_by_id(ext_id).unwrap().is_none());
        assert!(ext_img.is_file());
        assert!(locked_img.is_file());
        assert_eq!(store.purge_expired_deleted(0, 0).unwrap(), 0);
        drop(guard);
        assert_eq!(store.purge_expired_deleted(300_000, 200).unwrap(), 1);
        assert!(!locked_img.exists() && !locked_thumb.exists());
    }

    #[test]
    fn phase_b_toggle_pin_and_relative_reuse_and_ocr_error_text() {
        let store = fixture();
        store.pause.maintenance_paused.store(true, Ordering::Release);
        let mut cache = HashMap::new();
        assert_eq!(store.run_phase_b_batch(4, &mut cache).unwrap(), (0, vec![]));
        store.pause.maintenance_paused.store(false, Ordering::Release);

        let pixel = [44, 55, 66, 255];
        let (id, abs_path, _) = store.upsert_image(&pixel, None, 1, 1, "test").unwrap();
        let item = store.get_by_id(id).unwrap().unwrap();
        let rel_img = format!("images/{}", abs_path.file_name().unwrap().to_string_lossy());
        let rel_thumb = format!("images/{}", Path::new(&item.thumb_path).file_name().unwrap().to_string_lossy());
        store.conn.lock().unwrap().execute(
            "UPDATE clips SET image_path=?1, thumb_path=?2 WHERE id=?3",
            params![rel_img, rel_thumb, id],
        ).unwrap();
        let outcome = store.upsert_image_snapshot(
            &pixel, None, 1, 1, &item.hash, "Editor", "", SourceTrust::Authoritative,
        ).unwrap();
        assert!(matches!(outcome, UpsertImageOutcome::UpdatedVisible { id: same, .. } if same == id));
        assert_eq!(store.get_by_id(id).unwrap().unwrap().image_path, rel_img);

        store.conn.lock().unwrap().execute("UPDATE clips SET deleted_at=1, pinned=0 WHERE id=?1", [id]).unwrap();
        store.toggle_pin(id).unwrap();
        assert_eq!(store.conn.lock().unwrap().query_row("SELECT pinned FROM clips WHERE id=?1", [id], |r| r.get::<_, i64>(0)).unwrap(), 0);

        let (bad_id, _, _) = store.upsert_image(&[77, 88, 99, 255], None, 1, 1, "test").unwrap();
        store.conn.lock().unwrap().execute("UPDATE clips SET image_path=?1 WHERE id=?2", params![r"..\escape.png", bad_id]).unwrap();
        let mut text = "Bearer 123456789012345678901234".to_string();
        let err = store.store_ocr_result_classified(bad_id, &mut text, store.generation(), "skip", false, true).unwrap_err();
        assert!(err.contains("越界") && !err.contains("正被占用"), "{err}");

        store.upsert_text("hello", "test").unwrap();
        let (rows, count) = store.query("all", "", "   ", 10).unwrap();
        assert_eq!(count, 1);
        assert!(rows[0].match_source.is_empty());
    }
}

#[cfg(test)]
mod ecopaste_settings_tests {
    use super::*;

    #[test]
    fn ecopaste_ux_settings_default_and_sanitize() {
        let d = AppSettings::default();
        assert!(!d.single_click_paste);
        assert_eq!(d.card_density, "comfortable");
        assert_eq!(d.window_backdrop, "mica");
        assert_eq!(d.renderer_backend, "tiny-skia");
        let mut s = AppSettings::default();
        Storage::apply_setting_kv(&mut s, "single_click_paste", "1".into());
        Storage::apply_setting_kv(&mut s, "card_density", "compact".into());
        Storage::apply_setting_kv(&mut s, "window_backdrop", "acrylic".into());
        Storage::apply_setting_kv(&mut s, "renderer_backend", "wgpu".into());
        assert_eq!(s.renderer_backend, "wgpu");
        assert!(s.single_click_paste);
        assert_eq!((s.card_density.as_str(), s.window_backdrop.as_str()), ("compact", "acrylic"));
        Storage::apply_setting_kv(&mut s, "card_density", "huge".into());
        Storage::apply_setting_kv(&mut s, "window_backdrop", "glass".into());
        Storage::apply_setting_kv(&mut s, "renderer_backend", "invalid".into());
        assert_eq!(s.renderer_backend, "tiny-skia");
        assert_eq!((s.card_density.as_str(), s.window_backdrop.as_str()), ("comfortable", "mica"));
        let pairs = Storage::all_setting_pairs(&s);
        for key in ["single_click_paste", "card_density", "window_backdrop", "renderer_backend"] {
            assert!(pairs.iter().any(|(k, _)| *k == key), "{key}");
        }
    }
}
