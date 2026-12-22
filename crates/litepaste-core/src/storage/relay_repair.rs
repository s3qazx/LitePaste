//! 一次性修复同步软件把单图回声写成文件的历史记录。
use super::*;
use crate::fs_guard;
use std::path::{Component, Prefix};
use windows::{core::PCWSTR, Win32::Storage::FileSystem::GetDriveTypeW};

const MARKER: &str = "relay_file_images_repaired_v1";

struct FileEcho {
    id: i64,
    path: PathBuf,
    created: i64,
    group: i64,
    disposable: bool,
    thumb: String,
}

fn local_image(value: &str, source: &str) -> Option<PathBuf> {
    let mut paths = value.lines().map(str::trim).filter(|p| !p.is_empty());
    let raw = paths.next()?;
    let path = Path::new(raw);
    if paths.next().is_some()
        || !clipboard::is_image_file_path(raw)
        || !(clipboard::is_clipboard_relay_app(source)
            || clipboard::is_ephemeral_clipboard_image(raw))
        || !path.is_absolute()
        || fs_guard::is_unc_like(path)
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return None;
    };
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // 排除映射网络盘、离线卷与目录联接，不能把不可达误判为文件已删除。
    if !matches!(unsafe { GetDriveTypeW(PCWSTR(drive.as_ptr())) }, 2 | 3 | 6)
        || path
            .ancestors()
            .skip(1)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .any(|p| fs_guard::is_reparse_or_symlink(p).unwrap_or(true))
    {
        return None;
    }
    Some(path.to_owned())
}

fn pending_files(conn: &Connection) -> rusqlite::Result<Vec<FileEcho>> {
    // hash_ver=1/3 的文件引用来自外部归档，不能据此读取本机路径。
    let mut stmt = conn.prepare(
        "SELECT id,content,source_app,created_at,group_id,thumb_path,
                pinned=0 AND top_pinned=0 AND group_id=0 AND trim(note)='' AND trim(ocr_text)='' AND is_sensitive=0
         FROM clips WHERE kind='files' AND deleted_at=0 AND hash_ver NOT IN (1,3)
         AND rich_flags=0 AND NOT EXISTS(SELECT 1 FROM clip_payloads WHERE clip_id=clips.id)
         ORDER BY created_at,id",
    )?;
    let mut rows = stmt.query([])?;
    let mut files = Vec::new();
    while let Some(row) = rows.next()? {
        let Some(path) = local_image(&row.get::<_, String>(1)?, &row.get::<_, String>(2)?) else {
            continue;
        };
        files.push(FileEcho {
            id: row.get(0)?,
            path,
            created: row.get(3)?,
            group: row.get(4)?,
            thumb: row.get(5)?,
            disposable: row.get(6)?,
        });
    }
    Ok(files)
}

impl Storage {
    /// 启动期持有文件锁和数据库事务。失败时记录、完成标记、暂存原图一起回滚。
    pub fn repair_relay_file_images_v1(&self) -> Result<usize, String> {
        let generation = self.generation();
        let ready = || {
            !self.is_degraded_fallback()
                && !self.is_policy_untrusted()
                && !self.pause.is_capture_paused()
                && self.generation() == generation
        };
        if !ready() {
            return Ok(0);
        }
        let _files = self.file_gate.lock().map_err(migration_error)?;
        let conn = self.conn.lock().map_err(migration_error)?;
        if !ready()
            || conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1 AND value='1')",
                    [MARKER],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(migration_error)?
        {
            return Ok(0);
        }
        let root = self.data_dir();
        let tx = conn.unchecked_transaction().map_err(migration_error)?;
        let files = pending_files(&tx).map_err(migration_error)?;
        Self::ensure_db_instance_id(&tx).map_err(migration_error)?;
        let mut staged = StagedImageFilesGuard {
            data_dir: root.clone(),
            db_instance_id: Self::db_instance_id(&tx)?,
            stage_names: Vec::new(),
            files: Vec::new(),
            committed: false,
        };
        let mut garbage = Vec::new();
        let mut changed = 0;
        for file in &files {
            if !ready() {
                return Ok(0);
            }
            match fs::symlink_metadata(&file.path) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound && file.disposable => {
                    changed += tx
                        .execute("DELETE FROM clips WHERE id=?1", [file.id])
                        .map_err(migration_error)?;
                    garbage.push(file.thumb.clone());
                }
                Ok(meta) if meta.is_file() => {
                    if let Some(snapshot) = decode_file(&file.path) {
                        changed +=
                            usize::from(promote(&tx, file, &snapshot, &mut staged, &mut garbage)?);
                    }
                }
                _ => {}
            }
        }
        if !ready() {
            return Ok(0);
        }
        tx.execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,'1')",
            [MARKER],
        )
        .map_err(migration_error)?;
        tx.commit().map_err(migration_error)?;
        staged.commit();

        // 只回收已失去所有引用的受管缩略图，绝不删除用户原始文件。
        garbage.retain(|p| p.to_ascii_lowercase().ends_with("_thumb.png"));
        if ready() && !garbage.is_empty() {
            if let Ok(mut refs) = ImageReferences::load(&conn, &root) {
                // 用户复制的文件本身也可能位于 images/，迁移后原文件路径已不在 clips 表。
                for file in files {
                    refs.0
                        .entry(fs_guard::normalize_local_key(&file.path))
                        .or_default()
                        .insert(file.id);
                }
                for path in garbage {
                    let _ = self.remove_managed_file_locked(&path, None, Some(generation), &refs);
                }
            }
        }
        Ok(changed)
    }
}

fn promote(
    tx: &Connection,
    file: &FileEcho,
    snapshot: &ClipboardSnapshot,
    staged: &mut StagedImageFilesGuard,
    garbage: &mut Vec<String>,
) -> Result<bool, String> {
    let ClipboardSnapshot::Image {
        hash,
        rgba,
        width,
        height,
        is_animated,
        ..
    } = snapshot
    else {
        return Ok(false);
    };
    let root = &staged.data_dir;
    let images = root.join("images");
    let mut key = hash.clone();
    let mut original = None;
    let exact = tx
        .query_row(
            "SELECT image_path,group_id,kind='image' AND deleted_at=0 AND rich_flags=0
         AND NOT EXISTS(SELECT 1 FROM clip_payloads WHERE clip_id=clips.id)
         FROM clips WHERE hash=?1",
            [hash],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            },
        )
        .optional()
        .map_err(migration_error)?;
    let compatible = |group: i64| group == 0 || file.group == 0 || file.group == group;
    if let Some((path, group, active)) = exact {
        // 不复活软删除或敏感墓碑。单条记录只支持一个分组，冲突时保留双方。
        if !active || !compatible(group) {
            return Ok(false);
        }
        let path = root.join(path);
        if fs_guard::is_strict_managed_child_file(&path, &images, true) {
            if !matches!(decode_file(&path), Some(ClipboardSnapshot::Image {hash: disk, ..}) if disk == *hash)
            {
                return Ok(false);
            }
            original = Some(path);
        }
    } else if !is_animated {
        let signature = compute_visual_signature(*width, *height, rgba);
        let mut stmt = tx
            .prepare(
                "SELECT image_path,hash,group_id FROM clips WHERE kind='image' AND deleted_at=0
             AND width=?1 AND height=?2 AND created_at BETWEEN ?3 AND ?4
             AND rich_flags=0 AND NOT EXISTS(SELECT 1 FROM clip_payloads WHERE clip_id=clips.id)
             ORDER BY abs(created_at-?5),id",
            )
            .map_err(migration_error)?;
        let mut rows = stmt
            .query(params![
                width,
                height,
                file.created.saturating_sub(60_000),
                file.created.saturating_add(60_000),
                file.created
            ])
            .map_err(migration_error)?;
        while let Some(row) = rows.next().map_err(migration_error)? {
            let path = root.join(row.get::<_, String>(0).map_err(migration_error)?);
            if !fs_guard::is_strict_managed_child_file(&path, &images, true) {
                continue;
            }
            let Some(ClipboardSnapshot::Image {
                hash: other,
                rgba,
                width: w,
                height: h,
                is_animated: false,
                ..
            }) = decode_file(&path)
            else {
                continue;
            };
            if (w, h) != (*width, *height)
                || other != row.get::<_, String>(1).map_err(migration_error)?
                || !signature.is_similar(&compute_visual_signature(w, h, &rgba))
            {
                continue;
            }
            if !compatible(row.get(2).map_err(migration_error)?) {
                return Ok(false);
            }
            // 近似合并必须沿用已存图片的像素哈希和原图，不能将另一通道的哈希写到原图上。
            key = other;
            original = Some(path);
            break;
        }
    }
    let path = match original {
        Some(path) => path,
        None => {
            let before = staged.files.len();
            let path = store_original_staged(staged, snapshot)?;
            // 旧库可能已存在同名文件。只有校验像素一致之后才能复用。
            if staged.files.len() == before
                && !matches!(decode_file(&path), Some(ClipboardSnapshot::Image {hash: disk, ..}) if disk == *hash)
            {
                return Ok(false);
            }
            path
        }
    };
    tx.execute(
        "UPDATE clips SET kind='image',content=?1,image_path=?1,char_count=0,sub_kind=''
         WHERE id=?2 AND kind='files' AND deleted_at=0",
        params![path.to_string_lossy(), file.id],
    )
    .map_err(migration_error)?;
    Storage::merge_images(
        tx,
        &staged.data_dir,
        &key,
        *width,
        *height,
        &[file.id],
        garbage,
    )
    .map_err(migration_error)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::fixture;

    fn file(store: &Storage, path: &Path) -> i64 {
        store
            .upsert_files(&[path.to_string_lossy().into_owned()], "SyncClipboard.exe")
            .unwrap()
    }

    fn done(store: &Storage) -> bool {
        store
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1 AND value='1')",
                [MARKER],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[test]
    fn normal_startup_repairs_legacy_records_once_and_respects_the_marker() {
        let store = fixture();
        let root = store.data_dir();
        let open = || {
            Storage::open_with_env(
                StoragePaths {
                    bootstrap: root.clone(),
                    config_dir: Some(root.parent().unwrap().join("config")),
                },
                Arc::default(),
            )
            .unwrap()
        };
        let id = file(&store, &root.join("missing-at-upgrade.png"));
        assert!(!done(&store));
        drop(store);
        let upgraded = open();
        assert!(done(&upgraded));
        assert!(upgraded.get_by_id(id).unwrap().is_none());
        let later = file(&upgraded, &root.join("missing-after-upgrade.png"));
        drop(upgraded);
        let next = open();
        assert!(next.get_by_id(later).unwrap().is_some());
    }

    #[test]
    fn scenario_four_repairs_v2_echo_and_disposable_ghost_once() {
        let store = fixture();
        let (id, original, _) = store
            .upsert_image_with_exe(
                &[23, 45, 67, 255],
                None,
                1,
                1,
                "PixPin.exe",
                r"C:\PixPin.exe",
            )
            .unwrap();
        store.toggle_pin(id).unwrap();
        store.update_note(id, "截图备注").unwrap();
        store.update_ocr_text(id, "第一条 OCR").unwrap();
        let temp = store.data_dir().join("WeType/ClipboardTmp");
        fs::create_dir_all(&temp).unwrap();
        let echo_path = temp.join("sync.png");
        fs::copy(&original, &echo_path).unwrap();
        let echo = file(&store, &echo_path);
        let group = store.create_group("工作").unwrap();
        store.set_item_group(echo, group).unwrap();
        store.toggle_top_pin(echo).unwrap();
        store.update_note(echo, "中继备注").unwrap();
        store.update_ocr_text(echo, "另一条 OCR").unwrap();
        let missing = temp.join("gone_d.png");
        fs::copy(&original, &missing).unwrap();
        let ghost = file(&store, &missing);
        let thumb = store
            .ensure_thumb_for_item(&store.get_by_id(ghost).unwrap().unwrap())
            .unwrap();
        fs::remove_file(missing).unwrap();
        assert_eq!(store.get_by_id(echo).unwrap().unwrap().hash_ver, 2);
        assert_eq!(store.get_by_id(ghost).unwrap().unwrap().hash_ver, 2);

        assert_eq!(store.repair_relay_file_images_v1().unwrap(), 2);
        assert_eq!(store.total_count(), 1);
        let kept = store.get_by_id(id).unwrap().unwrap();
        assert_eq!(kept.kind, "image");
        assert_eq!(kept.source_app, "PixPin.exe");
        assert_eq!(kept.source_exe, r"C:\PixPin.exe");
        assert!(kept.pinned && kept.top_pinned && kept.group_id == group);
        assert!(kept.note.contains("截图备注") && kept.note.contains("中继备注"));
        assert!(kept.ocr_text.contains("第一条 OCR") && kept.ocr_text.contains("另一条 OCR"));
        assert!(original.is_file() && echo_path.is_file() && !thumb.exists());
        assert!(done(&store));
        let later = file(&store, &temp.join("later.png"));
        assert_eq!(store.repair_relay_file_images_v1().unwrap(), 0);
        assert!(store.get_by_id(later).unwrap().is_some());
    }

    #[test]
    fn nearby_static_transcode_keeps_the_existing_hash_and_respects_time_and_content() {
        for (offset, shade, count) in [(60_000, 101, 1), (60_001, 101, 2), (-60_000, 144, 2)] {
            let store = fixture();
            let (id, original, _) = store
                .upsert_image(
                    &[100, 100, 100, 255].repeat(16 * 16),
                    None,
                    16,
                    16,
                    "Weixin.exe",
                )
                .unwrap();
            let hash = store.get_by_id(id).unwrap().unwrap().hash;
            let path = store.data_dir().join("transcode.png");
            image::RgbaImage::from_pixel(16, 16, Rgba([shade, shade, shade, 255]))
                .save(&path)
                .unwrap();
            let echo = file(&store, &path);
            store.conn.lock().unwrap().execute(
                "UPDATE clips SET created_at=(SELECT created_at FROM clips WHERE id=?1)+?2 WHERE id=?3",
                params![id, offset, echo],
            ).unwrap();
            assert_eq!(store.repair_relay_file_images_v1().unwrap(), 1);
            assert_eq!(store.query("all", "image", "", 10).unwrap().1, count);
            let kept = store.get_by_id(id).unwrap().unwrap();
            assert_eq!(kept.hash, hash);
            assert_eq!(Path::new(&kept.image_path), original);
            assert!(path.is_file() && original.is_file());
        }
    }

    #[test]
    fn migration_skips_untrusted_paths_group_conflicts_and_protected_missing_files() {
        let store = fixture();
        let root = store.data_dir();
        let (id, original, _) = store
            .upsert_image(&[6, 7, 8, 255], None, 1, 1, "PixPin.exe")
            .unwrap();
        let group = store.create_group("甲").unwrap();
        store.set_item_group(id, group).unwrap();
        let path = root.join("two-groups.png");
        fs::copy(&original, &path).unwrap();
        let other = file(&store, &path);
        store
            .set_item_group(other, store.create_group("乙").unwrap())
            .unwrap();
        for attr in [
            "pinned=1",
            "top_pinned=1",
            "note='保留'",
            "group_id=1",
            "is_sensitive=1",
            "ocr_text='OCR'",
            "hash_ver=3",
        ] {
            let row = file(
                &store,
                &root.join(format!("row{}.png", store.total_count())),
            );
            store
                .conn
                .lock()
                .unwrap()
                .execute(&format!("UPDATE clips SET {attr} WHERE id=?1"), [row])
                .unwrap();
        }
        file(&store, Path::new(r"\\server\share\ClipboardTmp\gone.png"));
        file(&store, Path::new(r"relative\ClipboardTmp\gone.png"));
        file(&store, &root.join("parent/../gone.png"));
        let bad = root.join("undecodable.png");
        fs::write(&bad, b"not an image").unwrap();
        file(&store, &bad);
        store
            .upsert_files(
                &[
                    "C:\\ClipboardTmp\\one.png".into(),
                    "C:\\ClipboardTmp\\two.png".into(),
                ],
                "GameViewer.exe",
            )
            .unwrap();
        let before = store.total_count();
        assert_eq!(store.repair_relay_file_images_v1().unwrap(), 0);
        assert_eq!(store.total_count(), before);
        assert!(path.exists() && bad.exists() && original.exists());
    }

    #[test]
    fn repair_keeps_source_aliases_and_never_revives_a_tombstone() {
        let store = fixture();
        let root = store.data_dir();
        let source = root
            .join("images")
            .join(format!("{}_thumb.png", "d".repeat(64)));
        image::RgbaImage::from_pixel(4, 4, Rgba([12, 33, 44, 255]))
            .save(&source)
            .unwrap();
        let kept = file(&store, &source);
        let ghost = file(&store, &root.join("ClipboardTmp/gone.png"));
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE clips SET thumb_path=?1 WHERE id=?2",
                params![source.to_string_lossy(), ghost],
            )
            .unwrap();
        let (id, original, _) = store
            .upsert_image(&[5, 6, 7, 255], None, 1, 1, "PixPin.exe")
            .unwrap();
        let copy = root.join("second.png");
        fs::copy(&original, &copy).unwrap();
        let second = file(&store, &copy);
        store
            .conn
            .lock()
            .unwrap()
            .execute("UPDATE clips SET deleted_at=1 WHERE id=?1", [id])
            .unwrap();
        assert_eq!(store.repair_relay_file_images_v1().unwrap(), 2);
        assert!(source.is_file() && copy.is_file());
        assert!(store.get_by_id(ghost).unwrap().is_none());
        assert!(store.get_by_id(id).unwrap().is_none());
        assert_eq!(store.get_by_id(kept).unwrap().unwrap().kind, "image");
        assert_eq!(store.get_by_id(second).unwrap().unwrap().kind, "files");
    }

    #[test]
    fn repair_retries_after_pause_and_rolls_back_database_and_staged_image_on_failure() {
        let store = fixture();
        let root = store.data_dir();
        let path = root.join("WeType/ClipboardTmp/fresh.png");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        image::RgbaImage::from_pixel(4, 4, Rgba([71, 81, 91, 255]))
            .save(&path)
            .unwrap();
        let id = store
            .upsert_files(&[path.to_string_lossy().into_owned()], "")
            .unwrap();
        let ghost = file(&store, &root.join("WeType/ClipboardTmp/gone.png"));
        store.set_degraded_for_test(true);
        assert_eq!(store.repair_relay_file_images_v1().unwrap(), 0);
        store.set_degraded_for_test(false);
        store
            .pause
            .maintenance_paused
            .store(true, Ordering::Release);
        assert_eq!(store.repair_relay_file_images_v1().unwrap(), 0);
        store
            .pause
            .maintenance_paused
            .store(false, Ordering::Release);
        assert!(!done(&store));
        store.conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER fail_repair BEFORE INSERT ON settings WHEN new.key='relay_file_images_repaired_v1'
             BEGIN SELECT RAISE(ABORT, 'test rollback'); END;"
        ).unwrap();
        assert!(store.repair_relay_file_images_v1().is_err());
        assert!(!done(&store));
        assert_eq!(store.get_by_id(id).unwrap().unwrap().kind, "files");
        assert!(store.get_by_id(ghost).unwrap().is_some());
        assert!(path.is_file());
        assert_eq!(fs::read_dir(root.join("images")).unwrap().count(), 0);
        store
            .conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_repair")
            .unwrap();
        let paths = store.paths.clone();
        drop(store);
        let reopened = Storage::open_with_env(paths, Arc::default()).unwrap();
        let repaired = reopened.get_by_id(id).unwrap().unwrap();
        assert_eq!(repaired.kind, "image");
        assert!(done(&reopened) && reopened.get_by_id(ghost).unwrap().is_none());
        assert!(Path::new(&repaired.image_path).starts_with(root.join("images")));
        assert!(path.is_file() && Path::new(&repaired.image_path).is_file());
    }
}
