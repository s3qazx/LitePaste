use chrono::{Local, NaiveDateTime, TimeZone};
use directories::ProjectDirs;
use image::{imageops::FilterType, ImageBuffer, Rgba};
use rusqlite::{params, Connection, OpenFlags};
use rusqlite::functions::FunctionFlags;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
pub use crate::content::detect_text_sub_kind;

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
    pub theme_mode: String,         // "dark" | "light"
    pub window_position: String,    // "remember" | "follow" | "center"
    pub last_x: i32,
    pub last_y: i32,
    pub win_width: i32,             // 记住用户拖拽调整后的物理宽度（0 表示默认）
    pub win_height: i32,            // 记住用户拖拽调整后的物理高度（0 表示默认）
    pub confirm_delete: bool,
    pub blur_auto_hide: bool,
    pub show_taskbar_icon: bool,
    pub default_focus_search: bool,
    pub auto_clear_search: bool,
    pub back_top_on_show: bool,
    pub show_all_on_show: bool,
    pub auto_paste: String,         // "double" | "single" | "off"
    pub enable_ocr: bool,
    pub auto_sort_on_paste: bool,
    pub sort_mode: String,
    pub wake_hotkey: String,
    pub settings_hotkey: String,
    pub copy_sound: bool,
    pub run_as_admin: bool,
    pub auto_check_update: bool,
    pub secret_policy: String,
    pub excluded_apps: String,
    pub auto_favorite_on_note: bool,
    pub max_history: i32,           // 0 表示不限
    pub retention_days: i32,        // 0 表示永久
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme_mode: "dark".to_string(),
            window_position: "remember".to_string(),
            last_x: i32::MIN,
            last_y: i32::MIN,
            win_width: 440,
            win_height: 660,
            confirm_delete: false,
            blur_auto_hide: true,
            show_taskbar_icon: false,
            default_focus_search: true,
            auto_clear_search: false,
            back_top_on_show: false,
            show_all_on_show: false,
            auto_paste: "double".to_string(),
            enable_ocr: true,
            auto_sort_on_paste: false,
            sort_mode: "updated".into(),
            wake_hotkey: "Win+V".into(),
            settings_hotkey: "Alt+X".into(),
            copy_sound: false,
            run_as_admin: false,
            auto_check_update: false,
            secret_policy: "mask".into(),
            excluded_apps: String::new(),
            auto_favorite_on_note: false,
            max_history: 0,
            retention_days: 0,
        }
    }
}

/// 剪贴板记录数据结构
#[derive(Debug, Clone)]
pub struct ClipItem {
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
    pub updated_at: i64,
}

/// 本地 SQLite + 图片磁盘缓存存储层
#[derive(Clone)]
pub struct Storage {
    pub(crate) conn: Arc<Mutex<Connection>>,
    pub(crate) root: Arc<RwLock<PathBuf>>,
    pub(crate) file_gate: Arc<Mutex<()>>,
    pub(crate) generation: Arc<AtomicU64>,
}

#[derive(Debug)]
pub struct ClipGroup { pub id: i64, pub name: String, pub item_count: usize }

fn group_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 24 { return Err("分组名称须为 1 到 24 个字符".into()); }
    Ok(name)
}

pub(crate) fn migrate_v03_schema(conn: &Connection) -> Result<(), String> {
    let columns = conn.prepare("PRAGMA table_info(clips)").map_err(|e| e.to_string())?
        .query_map([], |r| r.get::<_, String>(1)).map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
    for column in ["top_pinned", "group_id", "use_count"] {
        if !columns.iter().any(|c| c == column) {
            conn.execute_batch(&format!("ALTER TABLE clips ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0"))
                .map_err(|e| e.to_string())?;
        }
    }
    conn.execute_batch("CREATE TABLE IF NOT EXISTS groups (
        id INTEGER PRIMARY KEY AUTOINCREMENT, eco_id TEXT NOT NULL DEFAULT '',
        name TEXT NOT NULL UNIQUE, sort_order INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS idx_clips_top_updated ON clips(deleted_at, top_pinned DESC, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_clips_group ON clips(group_id);").map_err(|e| e.to_string())
}

pub(crate) fn migrate_v04_schema(conn: &Connection) -> Result<(), String> {
    let columns = conn.prepare("PRAGMA table_info(clips)").map_err(|e|e.to_string())?
        .query_map([], |r|r.get::<_,String>(1)).map_err(|e|e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(|e|e.to_string())?;
    for column in ["rich_flags", "is_sensitive"] {
        if !columns.iter().any(|c| c == column) {
            conn.execute_batch(&format!("ALTER TABLE clips ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0")).map_err(|e|e.to_string())?;
        }
    }
    conn.execute_batch("CREATE TABLE IF NOT EXISTS clip_payloads (clip_id INTEGER PRIMARY KEY,
        html_blob BLOB NOT NULL DEFAULT X'', rtf_blob BLOB NOT NULL DEFAULT X'');
        CREATE TRIGGER IF NOT EXISTS clips_payload_delete AFTER DELETE ON clips BEGIN
            DELETE FROM clip_payloads WHERE clip_id=old.id; END;").map_err(|e|e.to_string())
}

impl Storage {
    /// 打开或初始化本地数据库与图片缓存目录
    pub fn open() -> Result<Self, String> {
        let proj_dirs = ProjectDirs::from("dev", "LitePaste", "LitePaste")
            .ok_or_else(|| "无法定位本地应用数据目录".to_string())?;
        let data_dir = proj_dirs.data_local_dir().to_path_buf();
        Self::open_at(Self::resolve_data_root(&data_dir))
    }

    pub(crate) fn open_at(data_dir: PathBuf) -> Result<Self, String> {
        let app_icons_dir = data_dir.join("app_icons");
        fs::create_dir_all(&app_icons_dir).map_err(|e| e.to_string())?;
        let images_dir = data_dir.join("images");
        fs::create_dir_all(&images_dir).map_err(|e| format!("创建数据目录失败: {e}"))?;

        let db_path = data_dir.join("litepaste.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("打开 SQLite 失败: {e}"))?;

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
        )
        .map_err(|e| format!("初始化数据表失败: {e}"))?;

        initialize_search(&conn).map_err(|e| format!("初始化搜索索引失败: {e}"))?;
        migrate_v03_schema(&conn)?;
        migrate_v04_schema(&conn)?;

        let storage = Self { conn: Arc::new(Mutex::new(conn)), root:Arc::new(RwLock::new(data_dir)), file_gate:Arc::new(Mutex::new(())), generation:Arc::new(AtomicU64::new(0)) };
        storage.purge_expired_deleted(300_000, 200)?;
        Ok(storage)
    }

    pub fn migrate_window_dip(&self, settings: &mut AppSettings, scale: f32) -> Result<(), String> {
        let migrated = self.conn.lock().map_err(|e| e.to_string())?
            .query_row("SELECT value FROM settings WHERE key = 'window_size_dip'", [], |r| r.get::<_, String>(0)).is_ok();
        if !migrated {
            if settings.win_width > 1000 { settings.win_width = (settings.win_width as f32 / scale).round() as i32; }
            if settings.win_height > 1000 { settings.win_height = (settings.win_height as f32 / scale).round() as i32; }
            if settings.win_width <= 0 { settings.win_width = 440; }
            if settings.win_height <= 0 { settings.win_height = 660; }
            self.save_settings(settings)?;
            self.conn.lock().map_err(|e| e.to_string())?.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES('window_size_dip', '1')", []).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// 返回本地数据根目录路径
    pub fn data_dir(&self) -> PathBuf { self.root.read().unwrap().clone() }
    pub fn generation(&self) -> u64 { self.generation.load(Ordering::Acquire) }
    pub(crate) fn resolve_data_root(bootstrap: &Path) -> PathBuf {
        if let Ok(path)=fs::read_to_string(bootstrap.join("data_root.txt")) {
            let path=PathBuf::from(path.trim());
            if path.is_absolute() && path.is_dir() {
                let probe=path.join(format!(".litepaste-access-{}",std::process::id()));
                if let Ok(file)=fs::OpenOptions::new().write(true).create_new(true).open(&probe) { drop(file);let _=fs::remove_file(probe);return path; }
            }
        }
        bootstrap.to_path_buf()
    }
    pub(crate) fn bootstrap_dir() -> Result<PathBuf,String> { ProjectDirs::from("dev","LitePaste","LitePaste").map(|p|p.data_local_dir().to_path_buf()).ok_or_else(||"无法定位引导目录".into()) }


    /// 读取持久化的应用设置
    pub fn load_settings(&self) -> AppSettings {
        let mut s = AppSettings::default();
        let Ok(conn) = self.conn.lock() else {
            return s;
        };
        let Ok(mut stmt) = conn.prepare("SELECT key, value FROM settings") else {
            return s;
        };
        if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (k, v) in rows.flatten() {
                match k.as_str() {
                    "theme_mode" => s.theme_mode = v,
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
                    "sort_mode" => s.sort_mode = v,
                    "wake_hotkey" => s.wake_hotkey = v,
                    "settings_hotkey" => s.settings_hotkey = v,
                    "copy_sound" => s.copy_sound = v == "1",
                    "run_as_admin" => s.run_as_admin = v == "1",
                    "auto_check_update" => s.auto_check_update = v == "1",
                    "secret_policy" => s.secret_policy = v,
                    "excluded_apps" => s.excluded_apps = v,
                    "auto_favorite_on_note" => s.auto_favorite_on_note = v == "1",
                    "auto_sort_on_paste" => s.auto_sort_on_paste = v == "1",
                    "max_history" => s.max_history = v.parse().unwrap_or(0),
                    "retention_days" => s.retention_days = v.parse().unwrap_or(0),
                    _ => {}
                }
            }
        }
        s
    }

    /// 保存应用设置到 SQLite
    pub fn save_settings(&self, s: &AppSettings) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let pairs = [
            ("confirm_delete", if s.confirm_delete { "1" } else { "0" }.to_string()),
            ("theme_mode", s.theme_mode.clone()),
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
            ("sort_mode", s.sort_mode.clone()),
            ("wake_hotkey", s.wake_hotkey.clone()),
            ("settings_hotkey", s.settings_hotkey.clone()),
            ("copy_sound", if s.copy_sound { "1" } else { "0" }.into()),
            ("run_as_admin", if s.run_as_admin { "1" } else { "0" }.into()),
            ("auto_check_update", if s.auto_check_update { "1" } else { "0" }.into()),
            ("secret_policy", s.secret_policy.clone()),
            ("excluded_apps", s.excluded_apps.clone()),
            ("auto_favorite_on_note", if s.auto_favorite_on_note { "1" } else { "0" }.into()),
            ("auto_sort_on_paste", if s.auto_sort_on_paste { "1" } else { "0" }.to_string()),
            ("max_history", s.max_history.to_string()),
            ("retention_days", s.retention_days.to_string()),
        ];
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        for (k, v) in pairs {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())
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

    /// 按历史上限与保留天数清理超限未收藏记录
    pub fn prune_history(&self, max_count: i32, retention_days: i32) -> Result<(), String> {
        self.purge_expired_deleted(300_000, 200)?;
        let mut files = Vec::new();
        {
            let conn = self.conn.lock().map_err(|e| e.to_string())?;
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
                    tx.execute("DELETE FROM clips WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
                    if !img.is_empty() || !thumb.is_empty() {
                        files.push((img, thumb));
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
                    tx.execute("DELETE FROM clips WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
                    if !img.is_empty() || !thumb.is_empty() {
                        files.push((img, thumb));
                    }
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
        }
        for (img, thumb) in files {
            self.remove_managed_file(&img);
            self.remove_managed_file(&thumb);
        }
        Ok(())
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
        let html = html.filter(|b| !b.is_empty() && b.len() <= crate::clipboard::RICH_LIMIT);
        let rtf = rtf.filter(|b| !b.is_empty() && b.len() <= crate::clipboard::RICH_LIMIT);
        let flags = i64::from(html.is_some()) | (i64::from(rtf.is_some()) << 1);
        let detected = detect_text_sub_kind(text);
        let sub = if !detected.is_empty() { detected } else if html.is_some() { "html" } else if rtf.is_some() { "rtf" } else { "" };
        let conn = self.conn.lock().map_err(|e|e.to_string())?;
        let tx = conn.unchecked_transaction().map_err(|e|e.to_string())?;
        let id = tx.query_row("INSERT INTO clips(kind,content,preview,hash,char_count,source_app,source_exe,created_at,updated_at,sub_kind,rich_flags,is_sensitive)
            VALUES('text',?1,?2,?3,?4,?5,?6,?7,?7,?8,?9,?10)
            ON CONFLICT(hash) DO UPDATE SET updated_at=excluded.updated_at,source_app=excluded.source_app,
            source_exe=CASE WHEN excluded.source_exe!='' THEN excluded.source_exe ELSE clips.source_exe END,
            deleted_at=0,sub_kind=excluded.sub_kind,rich_flags=excluded.rich_flags,is_sensitive=excluded.is_sensitive RETURNING id",
            params![text,Self::make_preview(text,240),Self::sha256_hex(format!("text:{text}").as_bytes()),text.chars().count() as i32,
                source_app,source_exe,Local::now().timestamp_millis(),sub,flags,is_sensitive], |r|r.get::<_,i64>(0)).map_err(|e|e.to_string())?;
        if flags != 0 {
            tx.execute("INSERT OR REPLACE INTO clip_payloads VALUES(?1,?2,?3)",params![id,html.unwrap_or_default(),rtf.unwrap_or_default()]).map_err(|e|e.to_string())?;
        } else { tx.execute("DELETE FROM clip_payloads WHERE clip_id=?1",[id]).map_err(|e|e.to_string())?; }
        tx.commit().map_err(|e|e.to_string())?;
        Ok(id)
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
    pub fn upsert_files_with_exe(&self, paths: &[String], source_app: &str, source_exe: &str) -> Result<i64, String> {
        let now = Local::now().timestamp_millis();
        let joined = paths.join("\n");
        let hash = Self::sha256_hex(format!("files:{joined}").as_bytes());

        let file_names: Vec<String> = paths
            .iter()
            .take(4)
            .map(|p| {
                Path::new(p)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(p)
                    .to_string()
            })
            .collect();
        let mut preview = file_names.join("\n");
        if paths.len() > 4 {
            preview.push_str(&format!("\n… 共 {} 个文件", paths.len()));
        }

        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if let Ok(existing_id) =
            conn.query_row("SELECT id FROM clips WHERE hash = ?1", params![hash], |r| {
                r.get::<_, i64>(0)
            })
        {
            conn.execute(
                "UPDATE clips SET updated_at = ?1, source_app = ?2, source_exe = CASE WHEN ?4 != '' THEN ?4 ELSE source_exe END, deleted_at = 0 WHERE id = ?3",
                params![now, source_app, existing_id, source_exe],
            )
            .map_err(|e| e.to_string())?;
            return Ok(existing_id);
        }

        conn.execute(
            "INSERT INTO clips (kind, content, preview, hash, char_count, source_app, created_at, updated_at, source_exe)
             VALUES ('files', ?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)",
            params![joined, preview, hash, paths.len() as i32, source_app, now, source_exe],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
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
        let _files=self.file_gate.lock().map_err(|e|e.to_string())?;
        let now = Local::now().timestamp_millis();
        let hash = Self::sha256_hex(raw_png.unwrap_or(rgba));

        let mut existing = None;
        {
            let conn = self.conn.lock().map_err(|e| e.to_string())?;
            if let Ok((existing_id, img_path, ocr_text, thumb_path)) = conn.query_row(
                "SELECT id, image_path, ocr_text, thumb_path FROM clips WHERE hash = ?1",
                params![hash],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)),
            ) {
                conn.execute(
                    "UPDATE clips SET updated_at = ?1, source_app = ?2, source_exe = CASE WHEN ?4 != '' THEN ?4 ELSE source_exe END, deleted_at = 0 WHERE id = ?3",
                    params![now, source_app, existing_id, source_exe],
                )
                .map_err(|e| e.to_string())?;
                if Path::new(&img_path).is_file() && Path::new(&thumb_path).is_file() {
                    return Ok((existing_id, PathBuf::from(img_path), ocr_text.is_empty()));
                }
                existing = Some((existing_id, ocr_text.is_empty()));
            }
        }

        // 将原图与缩略图落盘，避免在内存中常驻大量未压缩像素
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_raw(width, height, rgba.to_vec())
                .ok_or_else(|| "构造 RGBA 图像缓冲区失败".to_string())?;

        let image_path = self.data_dir().join("images").join(format!("{hash}.png"));
        let thumb_path = self.data_dir().join("images").join(format!("{hash}_thumb.png"));

        if let Some(png) = raw_png {
            fs::write(&image_path, png).map_err(|e| format!("保存原图失败: {e}"))?;
        } else {
            img.save(&image_path).map_err(|e| format!("保存原图失败: {e}"))?;
        }

        let dyn_img = image::DynamicImage::ImageRgba8(img);
        let thumb = if width > 360 || height > 200 {
            dyn_img.resize(360, 200, FilterType::Triangle)
        } else {
            dyn_img
        };
        thumb
            .save(&thumb_path)
            .map_err(|e| format!("保存缩略图失败: {e}"))?;

        let img_str = image_path.to_string_lossy().to_string();
        let thumb_str = thumb_path.to_string_lossy().to_string();
        let preview = format!("图片 {width} × {height}");

        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if let Some((id, needs_ocr)) = existing {
            conn.execute("UPDATE clips SET content = ?1, image_path = ?1, thumb_path = ?2 WHERE id = ?3",
                params![img_str, thumb_str, id]).map_err(|e| e.to_string())?;
            return Ok((id, image_path, needs_ocr));
        }
        conn.execute(
            "INSERT INTO clips (kind, content, preview, hash, image_path, thumb_path, width, height, source_app, created_at, updated_at, source_exe)
             VALUES ('image', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10)",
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

        Ok((conn.last_insert_rowid(), image_path, true))
    }

    /// 后台 OCR 完成后回写识别文本，支持“以文搜图”
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn update_ocr_text(&self, id:i64, text:&str)->Result<(),String> {self.update_ocr_current(id,text,self.generation())}
    pub fn update_ocr_current(&self, id: i64, ocr_text: &str, generation:u64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if self.generation()!=generation {return Err("旧数据目录的 OCR 任务已取消".into());}
        conn.execute(
            "UPDATE clips SET ocr_text = ?1 WHERE id = ?2",
            params![ocr_text.trim(), id],
        )
        .map_err(|e| e.to_string())?;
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
        let kw = keyword.to_lowercase();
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
            values.push(kw.clone().into());
            let n = values.len();
            match_column = format!("match_window_icase(content, ocr_text, note, ?{n})");
            conditions.push(format!("(contains_icase(content, ?{n}) OR contains_icase(ocr_text, ?{n}) OR contains_icase(source_app, ?{n}) OR contains_icase(note, ?{n}))"));
            if keyword.chars().count() >= 3 && !kw.contains('\0') {
                // 双引号转义为 FTS 短语，所有符号都按字面值处理。
                values.push(format!("\"{}\"", keyword.replace('"', "\"\"")).into());
                conditions.push(format!("clips.id IN (SELECT rowid FROM clips_fts WHERE clips_fts MATCH ?{})", values.len()));
            }
        }
        let filter = if conditions.is_empty() { String::new() } else { format!(" WHERE {}", conditions.join(" AND ")) };
        let filtered_count: usize = conn.query_row(
            &format!("SELECT COUNT(*) FROM clips{filter}"), rusqlite::params_from_iter(values.iter()), |r| r.get(0)
        ).map_err(|e| e.to_string())?;
        values.push((limit as i64).into());
        let sql = format!(
            "SELECT clips.id, kind,
             CASE WHEN kind = 'files' OR sub_kind = 'path' THEN substr(content, 1, 32768)
                  WHEN kind = 'text' AND char_count <= 64 THEN substr(content, 1, 64) ELSE '' END,
             preview, substr(ocr_text, 1, 240), image_path, thumb_path, width, height, char_count, source_app, pinned, updated_at, {match_column}, sub_kind, note, source_exe, top_pinned, group_id, COALESCE(g.name,''), use_count, rich_flags, is_sensitive
             FROM clips LEFT JOIN groups g ON g.id=clips.group_id{filter} ORDER BY {order} LIMIT ?{}", values.len());
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(
                rusqlite::params_from_iter(values.iter()),
                |r| {
                    Ok(ClipItem {
                        rich_flags: r.get(21)?, is_sensitive: r.get(22)?,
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
                "SELECT id, kind, content, preview, ocr_text, image_path, thumb_path, width, height, char_count, source_app, pinned, updated_at, sub_kind, note, source_exe, top_pinned, group_id, COALESCE((SELECT name FROM groups WHERE groups.id = clips.group_id),''), use_count, rich_flags, is_sensitive
                 FROM clips WHERE id = ?1 AND deleted_at = 0",
            )
            .map_err(|e| e.to_string())?;

        let mut rows = stmt
            .query_map(params![id], |r| {
                Ok(ClipItem {
                    rich_flags: r.get(20)?, is_sensitive: r.get(21)?,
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

    /// 切换收藏状态
    pub fn toggle_pin(&self, id: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE clips SET pinned = CASE WHEN pinned = 0 THEN 1 ELSE 0 END WHERE id = ?1",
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
        let Ok(_files)=self.file_gate.lock() else {return;};
        if path_str.is_empty() {
            return;
        }
        let p = Path::new(path_str);
        if p.starts_with(self.data_dir().join("images")) {
            let _ = fs::remove_file(p);
        }
    }

    /// 提取单张图片文件记录对应的真实磁盘路径（兼容 kind="image" 与单图片文件 kind="files"）
    pub fn resolve_image_source_path(item: &ClipItem) -> Option<PathBuf> {
        if item.kind == "image" && !item.image_path.is_empty() {
            let p = PathBuf::from(&item.image_path);
            if p.exists() {
                return Some(p);
            }
        } else if item.kind == "files" {
            let mut lines = item.content.lines().filter(|l| !l.trim().is_empty());
            if let (Some(first), None) = (lines.next(), lines.next()) {
                let first = first.trim();
                let ext = Path::new(first)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase());
                if matches!(
                    ext.as_deref(),
                    Some("png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif")
                ) {
                    let p = PathBuf::from(first);
                    if p.exists() {
                        return Some(p);
                    }
                }
            }
        }
        None
    }

    /// 按需为缺少缩略图的图片记录（含 EcoPaste 旧图及单张图片文件记录）懒生成缩略图并缓存路径
    pub fn ensure_thumb_for_item(&self, item: &ClipItem) -> Option<PathBuf> {
        let _files=self.file_gate.lock().ok()?;
        if self.get_by_id(item.id).ok()??.content != item.content { return None; }
        if !item.thumb_path.is_empty() {
            let p = PathBuf::from(&item.thumb_path);
            if p.exists() {
                return Some(p);
            }
        }
        let src = Self::resolve_image_source_path(item)?;
        let dyn_img = image::open(&src).ok()?;
        let src_str = src.to_string_lossy().to_string();
        let hash = Self::sha256_hex(src_str.as_bytes());
        let thumb_path = self.data_dir().join("images").join(format!("th_{hash}_thumb.png"));
        let thumb = if dyn_img.width() > 360 || dyn_img.height() > 200 {
            dyn_img.resize(360, 200, FilterType::Triangle)
        } else {
            dyn_img
        };
        thumb.save(&thumb_path).ok()?;

        let thumb_str = thumb_path.to_string_lossy().to_string();
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "UPDATE clips SET thumb_path = ?1 WHERE id = ?2",
                params![thumb_str, item.id],
            );
        }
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
        let (paths, removed) = {
            let conn = self.conn.lock().map_err(|e| e.to_string())?;
            let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
            let cutoff = Local::now().timestamp_millis().saturating_sub(max_age_ms);
            // 容量按完整批次回收；最新超大清空批次保留到过期，避免只恢复半批。
            let predicate = "deleted_at > 0 AND (deleted_at <= ?1 OR ?2 = 0 OR (deleted_at < (SELECT MAX(deleted_at) FROM clips) AND deleted_at <= COALESCE((SELECT deleted_at FROM clips WHERE deleted_at > 0 ORDER BY deleted_at DESC,id DESC LIMIT 1 OFFSET ?2),0)))";
            let paths = tx.prepare(&format!("SELECT image_path,thumb_path FROM clips WHERE {predicate}")).map_err(|e| e.to_string())?
                .query_map(params![cutoff,max_keep as i64], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).map_err(|e| e.to_string())?
                .collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
            let removed = tx.execute(&format!("DELETE FROM clips WHERE {predicate}"), params![cutoff,max_keep as i64]).map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            (paths, removed)
        };
        for (image,thumb) in paths { self.remove_managed_file(&image); self.remove_managed_file(&thumb); }
        Ok(removed)
    }

    pub fn ensure_app_icon(&self, source_exe: &str) -> Option<PathBuf> {
        let _files=self.file_gate.lock().ok()?;
        if source_exe.is_empty() || source_exe.starts_with(r"\\") || source_exe.starts_with("//") { return None; }
        let path = Path::new(source_exe);
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("png")) && path.is_file() { return Some(path.to_path_buf()); }
        let hash = Self::sha256_hex(source_exe.to_lowercase().as_bytes());
        let target = self.data_dir().join("app_icons").join(format!("app_{}.png", &hash[..24]));
        if !target.is_file() {
            let (w,h,pixels) = crate::clipboard::extract_exe_icon_rgba(path)?;
            image::save_buffer(&target, &pixels, w, h, image::ColorType::Rgba8).ok()?;
        }
        Some(target)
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
        let db = root.join(if modern { "db/clipboard.db" } else { "EcoPaste.db" });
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
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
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
            let mut insert = tx.prepare("INSERT INTO clips(kind,sub_kind,content,preview,ocr_text,note,hash,image_path,thumb_path,width,height,char_count,source_app,source_exe,pinned,deleted_at,created_at,updated_at,top_pinned,use_count,group_id)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'',?9,?10,?11,?12,?13,?14,0,?15,?16,?17,?18,?19)
                ON CONFLICT(hash) DO UPDATE SET deleted_at=0,pinned=MAX(clips.pinned,excluded.pinned),
                top_pinned=MAX(clips.top_pinned,excluded.top_pinned),use_count=MAX(clips.use_count,excluded.use_count),
                group_id=CASE WHEN clips.group_id=0 THEN excluded.group_id ELSE clips.group_id END,
                note=CASE WHEN excluded.note!='' THEN excluded.note ELSE clips.note END,
                sub_kind=CASE WHEN excluded.sub_kind!='' THEN excluded.sub_kind ELSE clips.sub_kind END,
                ocr_text=CASE WHEN clips.ocr_text='' THEN excluded.ocr_text ELSE clips.ocr_text END,
                source_app=CASE WHEN excluded.source_app!='' AND (clips.source_app='' OR clips.source_app='EcoPaste导入') THEN excluded.source_app ELSE clips.source_app END,
                source_exe=CASE WHEN clips.source_exe='' THEN excluded.source_exe ELSE clips.source_exe END,
                updated_at=MAX(clips.updated_at,excluded.updated_at)").map_err(|e| e.to_string())?;
            while let Some(row) = rows.next().map_err(|e| e.to_string())? {
                report.total_scanned += 1;
                let string = |n| row.get::<_,String>(n).map_err(|e| e.to_string());
                let mut kind = string(0)?;
                let mut sub = string(1)?;
                let mut content = string(2)?;
                let search = string(3)?;
                let summary = string(4)?;
                let width: i32 = row.get(5).map_err(|e| e.to_string())?;
                let height: i32 = row.get(6).map_err(|e| e.to_string())?;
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
                let rich_kind = if kind == "html" || sub == "html" { 1 } else if kind == "rtf" || sub == "rtf" { 2 } else { 0 };
                let payload = (rich_kind != 0 && content.len() <= crate::clipboard::RICH_LIMIT).then(||content.as_bytes().to_vec());
                if kind == "html" || kind == "rtf" { sub = kind.clone(); kind = "text".into(); }
                let (hash,preview,image_path,ocr,chars) = match kind.as_str() {
                    "text" => {
                        if sub == "html" || sub == "rtf" { content = if !search.trim().is_empty() { search.clone() } else if !summary.trim().is_empty() { summary } else if sub == "html" { crate::content::format_html_readable(content.as_bytes()) } else { content }; }
                        if content.trim().is_empty() { report.skipped += 1; continue; }
                        let detected=detect_text_sub_kind(&content);
                        if !detected.is_empty() { sub=detected.into(); }
                        (Self::sha256_hex(format!("text:{content}").as_bytes()),Self::make_preview(&content,240),String::new(),String::new(),content.chars().count() as i32)
                    }
                    "files" => {
                        let paths = if modern { content.lines().filter(|p| !p.trim().is_empty()).map(str::to_owned).collect() } else { parse_json_string_array(&content) };
                        if paths.is_empty() { report.skipped += 1; continue; }
                        content = paths.join("\n");
                        (Self::sha256_hex(format!("files:{content}").as_bytes()),Self::make_preview(&content,240),String::new(),String::new(),paths.len() as i32)
                    }
                    "image" => {
                        let path = if modern {
                            let name = Path::new(&content).file_name().and_then(|s| s.to_str()).unwrap_or("");
                            let shard = name.get(..2).unwrap_or("00");
                            root.join("resources/clipboard-images/origin").join(shard).join(name)
                        } else if Path::new(&content).is_absolute() { PathBuf::from(&content) } else { root.join("images").join(&content) };
                        if !path.is_file() { report.skipped += 1; continue; }
                        content = path.to_string_lossy().into_owned();
                        (Self::sha256_hex(format!("ecoimg:{content}").as_bytes()),format!("图片 {width} × {height}"),content.clone(),search,0)
                    }
                    _ => { report.skipped += 1; continue; }
                };
                let exists = tx.query_row("SELECT EXISTS(SELECT 1 FROM clips WHERE hash=?1)", [&hash], |r| r.get::<_,bool>(0)).map_err(|e| e.to_string())?;
                insert.execute(params![kind,sub,content,preview,ocr,note.trim(),hash,image_path,width,height,chars,source,source_exe,pinned,created,updated,top_pinned,use_count.max(0),group_id]).map_err(|e| e.to_string())?;
                if let Some(payload)=payload {
                    let id=tx.query_row("SELECT id FROM clips WHERE hash=?1",[&hash],|r|r.get::<_,i64>(0)).map_err(|e|e.to_string())?;
                    let (html,rtf)=if rich_kind==1 { (payload.as_slice(),&[][..]) } else { (&[][..],payload.as_slice()) };
                    tx.execute("INSERT INTO clip_payloads VALUES(?1,?2,?3) ON CONFLICT(clip_id) DO UPDATE SET html_blob=CASE WHEN length(excluded.html_blob)>0 THEN excluded.html_blob ELSE html_blob END, rtf_blob=CASE WHEN length(excluded.rtf_blob)>0 THEN excluded.rtf_blob ELSE rtf_blob END",params![id,html,rtf]).map_err(|e|e.to_string())?;
                    tx.execute("UPDATE clips SET rich_flags=rich_flags | ?2 WHERE id=?1",params![id,rich_kind]).map_err(|e|e.to_string())?;
                }
                if exists { report.skipped += 1; } else { report.imported += 1; }
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(report)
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

// 保留原文 UTF-8 边界，Unicode 小写展开也能定位；内存只随关键词长度增长。
pub(crate) fn match_range_icase(text: &str, keyword: &str) -> Option<(usize, usize)> {
    let needle: Vec<char> = keyword.to_lowercase().chars().collect();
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

fn match_window_icase(content: &str, ocr: &str, note: &str, keyword: &str) -> String {
    for text in [note, content, ocr] {
        if let Some((start, end)) = match_range_icase(text, keyword) {
            let left = text[..start].char_indices().rev().nth(47).map_or(0, |x| x.0);
            let right = text[end..].char_indices().nth(48).map_or(text.len(), |x| end + x.0);
            return text[left..right].to_string();
        }
    }
    String::new()
}

fn ensure_column(conn: &Connection, column: &str, declaration: &str) -> rusqlite::Result<()> {
    let columns = conn.prepare("PRAGMA table_info(clips)")?.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|name| name == column) { conn.execute_batch(&format!("ALTER TABLE clips ADD COLUMN {column} {declaration}"))?; }
    Ok(())
}

pub(crate) fn initialize_search(conn: &Connection) -> rusqlite::Result<()> {
    for column in ["sub_kind", "note", "source_exe"] { ensure_column(conn, column, "TEXT NOT NULL DEFAULT ''")?; }
    ensure_column(conn, "deleted_at", "INTEGER NOT NULL DEFAULT 0")?;
    conn.create_scalar_function("contains_icase", 2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let text = ctx.get::<String>(0)?;
            let needle = ctx.get::<String>(1)?;
            Ok(text.to_lowercase().contains(&needle.to_lowercase()))
        })?;
    conn.create_scalar_function("match_window_icase", 4,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(match_window_icase(ctx.get_raw(0).as_str()?, ctx.get_raw(1).as_str()?, ctx.get_raw(2).as_str()?, ctx.get_raw(3).as_str()?)))?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 2 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch("DROP TRIGGER IF EXISTS clips_ai; DROP TRIGGER IF EXISTS clips_ad; DROP TRIGGER IF EXISTS clips_au;
            DROP TABLE IF EXISTS clips_fts;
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
            DROP INDEX IF EXISTS idx_clips_page; DROP INDEX IF EXISTS idx_clips_kind_page; DROP INDEX IF EXISTS idx_clips_pinned_page;
            CREATE INDEX idx_clips_page ON clips(deleted_at,updated_at DESC,id DESC);
            CREATE INDEX idx_clips_kind_page ON clips(deleted_at,kind,updated_at DESC,id DESC);
            CREATE INDEX idx_clips_pinned_page ON clips(deleted_at,pinned,updated_at DESC,id DESC);
            CREATE INDEX IF NOT EXISTS idx_clips_deleted_at ON clips(deleted_at) WHERE deleted_at > 0;
            INSERT INTO clips_fts(clips_fts) VALUES('rebuild'); PRAGMA user_version = 2;")?;
        {
            let mut rows = tx.prepare("SELECT id,content FROM clips WHERE kind = 'text' AND sub_kind = ''")?;
            let mut rows = rows.query([])?;
            while let Some(row) = rows.next()? {
                let content: String = row.get(1)?;
                let kind = detect_text_sub_kind(&content);
                if !kind.is_empty() { tx.execute("UPDATE clips SET sub_kind = ?1 WHERE id = ?2", params![kind,row.get::<_,i64>(0)?])?; }
            }
        }
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    pub(crate) fn fixture() -> Storage {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join("storage-tests")
            .join(format!("{}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(), NEXT.fetch_add(1, Ordering::Relaxed)));
        Storage::open_at(root).unwrap()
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
        for seconds in 45..=59 { assert_eq!(crate::format_relative_time_at(now.timestamp_millis()-seconds*1000,now),"刚刚"); }
        assert_eq!(crate::format_relative_time_at(Local.with_ymd_and_hms(2025,10,12,10,16,0).unwrap().timestamp_millis(),now),"2025-10-12 10:16");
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
    fn settings_and_pruning_roll_back_on_error() {
        let store = fixture();
        let original = AppSettings::default();
        store.save_settings(&original).unwrap();
        store.conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER reject_setting BEFORE UPDATE ON settings WHEN new.key = 'retention_days'
             BEGIN SELECT RAISE(ABORT, 'test rollback'); END;").unwrap();
        let updated = AppSettings { theme_mode: "light".into(), ..original };
        assert!(store.save_settings(&updated).is_err());
        assert_eq!(store.load_settings().theme_mode, "dark");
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
            let (before, hit, after) = crate::extract_match_snippet(&row.match_source, "", "needle").unwrap();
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
}
