use chrono::{Local, NaiveDateTime, TimeZone};
use directories::ProjectDirs;
use image::{imageops::FilterType, ImageBuffer, Rgba};
use rusqlite::{params, Connection, OpenFlags};
use rusqlite::functions::FunctionFlags;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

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
    pub blur_auto_hide: bool,
    pub show_taskbar_icon: bool,
    pub default_focus_search: bool,
    pub auto_clear_search: bool,
    pub back_top_on_show: bool,
    pub show_all_on_show: bool,
    pub auto_paste: String,         // "double" | "single" | "off"
    pub enable_ocr: bool,
    pub auto_sort_on_paste: bool,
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
            blur_auto_hide: true,
            show_taskbar_icon: false,
            default_focus_search: true,
            auto_clear_search: false,
            back_top_on_show: false,
            show_all_on_show: false,
            auto_paste: "double".to_string(),
            enable_ocr: true,
            auto_sort_on_paste: false,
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
    pub match_source: String,
    pub ocr_text: String,   // 图片离线 OCR 识别文本
    pub image_path: String, // 原图路径
    pub thumb_path: String, // 缩略图路径
    pub width: i32,
    pub height: i32,
    pub char_count: i32,
    pub source_app: String,
    pub pinned: bool,
    pub updated_at: i64,
}

/// 本地 SQLite + 图片磁盘缓存存储层
#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
    data_dir: PathBuf,
    images_dir: PathBuf,
}

impl Storage {
    /// 打开或初始化本地数据库与图片缓存目录
    pub fn open() -> Result<Self, String> {
        let proj_dirs = ProjectDirs::from("dev", "LitePaste", "LitePaste")
            .ok_or_else(|| "无法定位本地应用数据目录".to_string())?;
        let data_dir = proj_dirs.data_local_dir().to_path_buf();
        Self::open_at(data_dir)
    }

    fn open_at(data_dir: PathBuf) -> Result<Self, String> {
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

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            data_dir,
            images_dir,
        })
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
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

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
                    "blur_auto_hide" => s.blur_auto_hide = v == "1",
                    "show_taskbar_icon" => s.show_taskbar_icon = v == "1",
                    "default_focus_search" => s.default_focus_search = v == "1",
                    "auto_clear_search" => s.auto_clear_search = v == "1",
                    "back_top_on_show" => s.back_top_on_show = v == "1",
                    "show_all_on_show" => s.show_all_on_show = v == "1",
                    "auto_paste" => s.auto_paste = v,
                    "enable_ocr" => s.enable_ocr = v == "1",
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
    pub fn touch_item(&self, id: i64) -> Result<(), String> {
        let now = Local::now().timestamp_millis();
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE clips SET updated_at = ?1 WHERE id = ?2",
            params![now, id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 按历史上限与保留天数清理超限未收藏记录
    pub fn prune_history(&self, max_count: i32, retention_days: i32) -> Result<(), String> {
        let mut files = Vec::new();
        {
            let conn = self.conn.lock().map_err(|e| e.to_string())?;
            let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
            if retention_days > 0 {
                let cutoff = Local::now().timestamp_millis() - (retention_days as i64) * 86_400_000;
                let mut stmt = tx
                    .prepare(
                        "SELECT id, image_path, thumb_path FROM clips
                         WHERE pinned = 0 AND updated_at < ?1",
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
                         WHERE pinned = 0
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
    pub fn upsert_text(&self, text: &str, source_app: &str) -> Result<i64, String> {
        let now = Local::now().timestamp_millis();
        let hash = Self::sha256_hex(format!("text:{text}").as_bytes());
        let preview = Self::make_preview(text, 240);
        let char_count = text.chars().count() as i32;

        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if let Ok(existing_id) =
            conn.query_row("SELECT id FROM clips WHERE hash = ?1", params![hash], |r| {
                r.get::<_, i64>(0)
            })
        {
            conn.execute(
                "UPDATE clips SET updated_at = ?1, source_app = ?2 WHERE id = ?3",
                params![now, source_app, existing_id],
            )
            .map_err(|e| e.to_string())?;
            return Ok(existing_id);
        }

        conn.execute(
            "INSERT INTO clips (kind, content, preview, hash, char_count, source_app, created_at, updated_at)
             VALUES ('text', ?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![text, preview, hash, char_count, source_app, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    /// 写入或置顶文件列表记录
    pub fn upsert_files(&self, paths: &[String], source_app: &str) -> Result<i64, String> {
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
                "UPDATE clips SET updated_at = ?1, source_app = ?2 WHERE id = ?3",
                params![now, source_app, existing_id],
            )
            .map_err(|e| e.to_string())?;
            return Ok(existing_id);
        }

        conn.execute(
            "INSERT INTO clips (kind, content, preview, hash, char_count, source_app, created_at, updated_at)
             VALUES ('files', ?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![joined, preview, hash, paths.len() as i32, source_app, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    /// 写入或置顶图片记录，返回 (记录ID, 原图路径, 是否为新图片需触发OCR)
    pub fn upsert_image(
        &self,
        rgba: &[u8],
        raw_png: Option<&[u8]>,
        width: u32,
        height: u32,
        source_app: &str,
    ) -> Result<(i64, PathBuf, bool), String> {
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
                    "UPDATE clips SET updated_at = ?1, source_app = ?2 WHERE id = ?3",
                    params![now, source_app, existing_id],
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

        let image_path = self.images_dir.join(format!("{hash}.png"));
        let thumb_path = self.images_dir.join(format!("{hash}_thumb.png"));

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
            "INSERT INTO clips (kind, content, preview, hash, image_path, thumb_path, width, height, source_app, created_at, updated_at)
             VALUES ('image', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
            params![
                img_str,
                preview,
                hash,
                img_str,
                thumb_str,
                width as i32,
                height as i32,
                source_app,
                now
            ],
        )
        .map_err(|e| e.to_string())?;

        Ok((conn.last_insert_rowid(), image_path, true))
    }

    /// 后台 OCR 完成后回写识别文本，支持“以文搜图”
    pub fn update_ocr_text(&self, id: i64, ocr_text: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE clips SET ocr_text = ?1 WHERE id = ?2",
            params![ocr_text.trim(), id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 按范围（全部/收藏）、类型（不限/文本/图片/文件）与关键词叠加查询，同时返回当前筛选结果总数
    pub fn query(
        &self,
        range: &str,
        category: &str,
        keyword: &str,
        limit: usize,
    ) -> Result<(Vec<ClipItem>, usize), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let kw = keyword.to_lowercase();
        let mut conditions = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if matches!(range, "favorite" | "pinned") {
            conditions.push("pinned = 1".to_string());
        }
        if matches!(category, "text" | "image" | "files") {
            values.push(category.to_string().into());
            conditions.push(format!("kind = ?{}", values.len()));
        }
        let mut match_column = "''".to_string();
        if !kw.is_empty() {
            values.push(kw.clone().into());
            let n = values.len();
            match_column = format!("match_window_icase(content, ocr_text, ?{n})");
            conditions.push(format!("(contains_icase(content, ?{n}) OR contains_icase(ocr_text, ?{n}) OR contains_icase(source_app, ?{n}))"));
            if keyword.chars().count() >= 3 && !kw.contains('\0') {
                // 双引号转义为 FTS 短语，所有符号都按字面值处理。
                values.push(format!("\"{}\"", keyword.replace('"', "\"\"")).into());
                conditions.push(format!("id IN (SELECT rowid FROM clips_fts WHERE clips_fts MATCH ?{})", values.len()));
            }
        }
        let filter = if conditions.is_empty() { String::new() } else { format!(" WHERE {}", conditions.join(" AND ")) };
        let filtered_count: usize = conn.query_row(
            &format!("SELECT COUNT(*) FROM clips{filter}"), rusqlite::params_from_iter(values.iter()), |r| r.get(0)
        ).map_err(|e| e.to_string())?;
        values.push((limit as i64).into());
        let sql = format!(
            "SELECT id, kind,
             CASE WHEN kind = 'files' THEN substr(content, 1, 32768)
                  WHEN kind = 'text' AND char_count <= 64 THEN substr(content, 1, 64) ELSE '' END,
             preview, substr(ocr_text, 1, 240), image_path, thumb_path, width, height, char_count, source_app, pinned, updated_at, {match_column}
             FROM clips{filter} ORDER BY updated_at DESC, id DESC LIMIT ?{}", values.len());
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(
                rusqlite::params_from_iter(values.iter()),
                |r| {
                    Ok(ClipItem {
                        match_source: r.get(13)?,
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
                "SELECT id, kind, content, preview, ocr_text, image_path, thumb_path, width, height, char_count, source_app, pinned, updated_at
                 FROM clips WHERE id = ?1",
            )
            .map_err(|e| e.to_string())?;

        let mut rows = stmt
            .query_map(params![id], |r| {
                Ok(ClipItem {
                    match_source: String::new(),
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
        if path_str.is_empty() {
            return;
        }
        let p = Path::new(path_str);
        if p.starts_with(&self.images_dir) {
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
        let thumb_path = self.images_dir.join(format!("th_{hash}_thumb.png"));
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
    pub fn clear_unpinned(&self) -> Result<(), String> {
        let paths: Vec<(String, String)> = {
            let conn = self.conn.lock().map_err(|e| e.to_string())?;
            let mut stmt = conn
                .prepare("SELECT image_path, thumb_path FROM clips WHERE pinned = 0 AND (image_path != '' OR thumb_path != '')")
                .map_err(|e| e.to_string())?;
            let list: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| e.to_string())?
                .flatten()
                .collect();
            conn.execute("DELETE FROM clips WHERE pinned = 0", [])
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
            .and_then(|c| c.query_row("SELECT COUNT(*) FROM clips", [], |r| r.get::<_, i64>(0)).ok())
            .unwrap_or(0) as usize
    }

    /// 只读扫描并导入本机原 EcoPaste 的历史记录与收藏夹（幂等去重，不修改原库）
    pub fn import_from_ecopaste(&self) -> Result<ImportReport, String> {
        let eco_dir = detect_ecopaste_data_dir()
            .ok_or_else(|| "未检测到本机 EcoPaste 数据库目录".to_string())?;
        let eco_db = eco_dir.join("EcoPaste.db");
        if !eco_db.exists() {
            return Err(format!("未找到 EcoPaste 数据库文件: {}", eco_db.display()));
        }
        let eco_images_dir = eco_dir.join("images");

        let src_conn = Connection::open_with_flags(&eco_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("只读打开 EcoPaste.db 失败: {e}"))?;

        let mut stmt = src_conn
            .prepare(
                "SELECT type, value, search, width, height, favorite, CAST(createTime AS TEXT)
                 FROM history
                 ORDER BY createTime ASC",
            )
            .map_err(|e| format!("读取 EcoPaste history 表失败: {e}"))?;

        struct EcoRow {
            kind: String,
            value: String,
            search: String,
            width: i32,
            height: i32,
            favorite: bool,
            create_time: String,
        }

        let rows: Vec<EcoRow> = stmt
            .query_map([], |r| {
                Ok(EcoRow {
                    kind: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    value: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    search: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    width: r.get::<_, Option<i32>>(3)?.unwrap_or(0),
                    height: r.get::<_, Option<i32>>(4)?.unwrap_or(0),
                    favorite: r.get::<_, Option<i64>>(5)?.unwrap_or(0) != 0,
                    create_time: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                })
            })
            .map_err(|e| format!("查询 EcoPaste 记录失败: {e}"))?
            .flatten()
            .collect();

        let total_scanned = rows.len();
        let mut imported = 0usize;
        let mut skipped = 0usize;

        let mut dst = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = dst.transaction().map_err(|e| format!("开启事务失败: {e}"))?;

        {
            let mut insert_stmt = tx
                .prepare(
                    "INSERT OR IGNORE INTO clips
                     (kind, content, preview, ocr_text, hash, image_path, thumb_path, width, height, char_count, source_app, pinned, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, '', ?7, ?8, ?9, 'EcoPaste导入', ?10, ?11, ?11)",
                )
                .map_err(|e| e.to_string())?;

            for row in rows {
                let ts_ms = parse_ecopaste_time(&row.create_time);
                let pinned = if row.favorite { 1i64 } else { 0i64 };

                let inserted = match row.kind.as_str() {
                    "text" | "html" | "rtf" => {
                        let text = if row.kind == "text" {
                            row.value
                        } else if !row.search.trim().is_empty() {
                            row.search
                        } else {
                            row.value
                        };
                        if text.trim().is_empty() {
                            0
                        } else {
                            let hash = Self::sha256_hex(format!("text:{text}").as_bytes());
                            let preview = Self::make_preview(&text, 240);
                            let chars = text.chars().count() as i32;
                            insert_stmt
                                .execute(params![
                                    "text", text, preview, "", hash, "", 0, 0, chars, pinned, ts_ms
                                ])
                                .unwrap_or(0)
                        }
                    }
                    "files" => {
                        let paths = parse_json_string_array(&row.value);
                        if paths.is_empty() {
                            0
                        } else {
                            let joined = paths.join("\n");
                            let hash = Self::sha256_hex(format!("files:{joined}").as_bytes());
                            let names: Vec<String> = paths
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
                            let mut preview = names.join("\n");
                            if paths.len() > 4 {
                                preview.push_str(&format!("\n… 共 {} 个文件", paths.len()));
                            }
                            insert_stmt
                                .execute(params![
                                    "files",
                                    joined,
                                    preview,
                                    "",
                                    hash,
                                    "",
                                    0,
                                    0,
                                    paths.len() as i32,
                                    pinned,
                                    ts_ms
                                ])
                                .unwrap_or(0)
                        }
                    }
                    "image" => {
                        let img_path = if Path::new(&row.value).is_absolute() {
                            PathBuf::from(&row.value)
                        } else {
                            eco_images_dir.join(&row.value)
                        };
                        if !img_path.exists() {
                            0
                        } else {
                            let img_str = img_path.to_string_lossy().to_string();
                            let hash = Self::sha256_hex(format!("ecoimg:{img_str}").as_bytes());
                            let preview = format!("图片 {} × {}", row.width, row.height);
                            insert_stmt
                                .execute(params![
                                    "image",
                                    img_str,
                                    preview,
                                    row.search.trim(),
                                    hash,
                                    img_str,
                                    row.width,
                                    row.height,
                                    0,
                                    pinned,
                                    ts_ms
                                ])
                                .unwrap_or(0)
                        }
                    }
                    _ => 0,
                };

                if inserted > 0 {
                    imported += 1;
                } else {
                    skipped += 1;
                }
            }
        }

        tx.commit().map_err(|e| format!("提交导入事务失败: {e}"))?;
        Ok(ImportReport {
            imported,
            skipped,
            total_scanned,
        })
    }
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

fn match_window_icase(content: &str, ocr: &str, keyword: &str) -> String {
    for text in [content, ocr] {
        if let Some((start, end)) = match_range_icase(text, keyword) {
            let left = text[..start].char_indices().rev().nth(47).map_or(0, |x| x.0);
            let right = text[end..].char_indices().nth(48).map_or(text.len(), |x| end + x.0);
            return text[left..right].to_string();
        }
    }
    String::new()
}

fn initialize_search(conn: &Connection) -> rusqlite::Result<()> {
    conn.create_scalar_function("contains_icase", 2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let text = ctx.get::<String>(0)?;
            let needle = ctx.get::<String>(1)?;
            Ok(text.to_lowercase().contains(&needle.to_lowercase()))
        })?;
    conn.create_scalar_function("match_window_icase", 3,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(match_window_icase(ctx.get_raw(0).as_str()?, ctx.get_raw(1).as_str()?, ctx.get_raw(2).as_str()?)))?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 1 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch("CREATE VIRTUAL TABLE clips_fts USING fts5(content, ocr_text, source_app, content='clips', content_rowid='id', tokenize='trigram');
            CREATE TRIGGER clips_ai AFTER INSERT ON clips BEGIN
                INSERT INTO clips_fts(rowid, content, ocr_text, source_app) VALUES(new.id, new.content, new.ocr_text, new.source_app);
            END;
            CREATE TRIGGER clips_ad AFTER DELETE ON clips BEGIN
                INSERT INTO clips_fts(clips_fts, rowid, content, ocr_text, source_app) VALUES('delete', old.id, old.content, old.ocr_text, old.source_app);
            END;
            CREATE TRIGGER clips_au AFTER UPDATE OF content, ocr_text, source_app ON clips BEGIN
                INSERT INTO clips_fts(clips_fts, rowid, content, ocr_text, source_app) VALUES('delete', old.id, old.content, old.ocr_text, old.source_app);
                INSERT INTO clips_fts(rowid, content, ocr_text, source_app) VALUES(new.id, new.content, new.ocr_text, new.source_app);
            END;
            CREATE INDEX idx_clips_page ON clips(updated_at DESC, id DESC);
            CREATE INDEX idx_clips_kind_page ON clips(kind, updated_at DESC, id DESC);
            CREATE INDEX idx_clips_pinned_page ON clips(pinned, updated_at DESC, id DESC);
            INSERT INTO clips_fts(clips_fts) VALUES('rebuild');
            PRAGMA user_version = 1;")?;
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
            .join(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        Storage::open_at(root).unwrap()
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
        initialize_search(&conn).unwrap();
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
        let config_dir = store.data_dir.join("eco-config");
        let custom_dir = store.data_dir.join("自定义😀");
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
