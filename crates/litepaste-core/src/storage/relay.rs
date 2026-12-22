//! 同步软件可能将同一张图在文件、位图和 PNG 间反复转换。
use super::*;

pub(super) struct VisualSig {
    dhash: u64,
    rgb: [[u8; 3]; 256],
}

impl VisualSig {
    pub(super) fn is_similar(&self, other: &Self) -> bool {
        if (self.dhash ^ other.dhash).count_ones() > 2 {
            return false;
        }
        let mut total = 0;
        let mut tiles = [0u32; 16];
        for (i, (a, b)) in self.rgb.iter().zip(&other.rgb).enumerate() {
            let error = (0..3).map(|c| u32::from(a[c].abs_diff(b[c]))).sum::<u32>();
            total += error;
            tiles[i / 64 * 4 + i % 16 / 4] += error;
        }
        // 全图 MAD <= 2.5，4×4 个子块各自 MAD <= 6。
        total * 2 <= 5 * 256 * 3 && tiles.iter().all(|&error| error <= 6 * 16 * 3)
    }
}

// 输入来自已校验尺寸的静态 RGBA 图。小于 16 像素的边重复取样，避免空块。
pub(super) fn compute_visual_signature(width: u32, height: u32, rgba: &[u8]) -> VisualSig {
    let (w, h) = (width as usize, height as usize);
    let mut rgb = [[0; 3]; 256];
    for (i, cell) in rgb.iter_mut().enumerate() {
        let (x, y) = (i % 16, i / 16);
        let (left, top) = (x * w / 16, y * h / 16);
        let right = ((x + 1) * w / 16).max(left + 1);
        let bottom = ((y + 1) * h / 16).max(top + 1);
        let mut sum = [0u64; 3];
        for row in top..bottom {
            for px in rgba[(row * w + left) * 4..(row * w + right) * 4]
                .as_chunks::<4>()
                .0
            {
                let a = u64::from(px[3]);
                for c in 0..3 {
                    sum[c] += u64::from(px[c]) * a + 255 * (255 - a);
                }
            }
        }
        let scale = ((right - left) * (bottom - top)) as u64 * 255;
        for c in 0..3 {
            cell[c] = ((sum[c] + scale / 2) / scale) as u8;
        }
    }
    // 由同一网格重采样成 9×8 的亮度图，比较每行的 8 对相邻值。
    let luma = |x: usize, y: usize| {
        let start = x * 16 / 9;
        let end = (x + 1) * 16 / 9;
        let mut sum = 0;
        for row in y * 2..y * 2 + 2 {
            for pixel in &rgb[row * 16 + start..row * 16 + end] {
                let [r, g, b] = pixel.map(u32::from);
                sum += 299 * r + 587 * g + 114 * b;
            }
        }
        sum / (2000 * (end - start) as u32)
    };
    let mut dhash = 0;
    for y in 0..8 {
        let mut prev = luma(0, y);
        for x in 1..9 {
            let next = luma(x, y);
            dhash = (dhash << 1) | u64::from(prev > next);
            prev = next;
        }
    }
    VisualSig { dhash, rgb }
}

fn latest_active_id(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM clips WHERE deleted_at=0 ORDER BY updated_at DESC,id DESC LIMIT 1",
        [],
        |r| r.get(0),
    )
    .optional()
}

pub(super) fn absorbs_echo(
    conn: &Connection,
    id: i64,
    updated: i64,
    now: i64,
) -> Result<bool, String> {
    Ok(now.saturating_sub(updated) < 300_000
        || latest_active_id(conn).map_err(migration_error)? == Some(id))
}

pub(super) fn absorbs_content(
    conn: &Connection,
    hash: &str,
    app: &str,
    now: i64,
) -> Result<bool, String> {
    if authoritative(app) {
        return Ok(false);
    }
    if clipboard::check_clip_writeback(hash).is_some() {
        return Ok(true);
    }
    if !clipboard::is_clipboard_relay_app(app) {
        return Ok(false);
    }
    let row = conn
        .query_row(
            "SELECT id,updated_at FROM clips WHERE hash=?1 AND deleted_at=0",
            [hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(migration_error)?;
    match row {
        Some((id, updated)) => absorbs_echo(conn, id, updated, now),
        None => Ok(false),
    }
}

impl Storage {
    pub(super) fn near_relay_image(
        &self,
        image: &image::RgbaImage,
        trust: SourceTrust,
        now: i64,
    ) -> Result<Option<(ClipItem, PathBuf)>, String> {
        let (width, height) = image.dimensions();
        if width == 0 || height == 0 {
            return Ok(None);
        }
        let candidates = {
            let conn = self.conn.lock().map_err(migration_error)?;
            let latest = latest_active_id(&conn).map_err(migration_error)?;
            let mut stmt = conn
                .prepare(
                    "SELECT id,source_app FROM clips WHERE kind='image' AND deleted_at=0
                 AND width=?1 AND height=?2 AND (updated_at>=?3 OR id=?4)
                 ORDER BY updated_at DESC,id DESC LIMIT 3",
                )
                .map_err(migration_error)?;
            let rows = stmt
                .query_map(params![width, height, now - 180_000, latest], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(migration_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(migration_error)?
        };
        // 先筛来源，再在数据库锁外解码，普通的本地连续截图不参与近似合并。
        let mut signature = None;
        for (id, source) in candidates {
            if trust != SourceTrust::Relay && !clipboard::is_clipboard_relay_app(&source) {
                continue;
            }
            let Some(item) = self.get_by_id(id)? else {
                continue;
            };
            let Some(path) = self.resolve_image_source_path(&item) else {
                continue;
            };
            let Some(ClipboardSnapshot::Image {
                rgba,
                width: w,
                height: h,
                is_animated: false,
                hash,
                ..
            }) = decode_file(&path)
            else {
                continue;
            };
            if (w, h) != (width, height) || item.hash != hash {
                continue;
            }
            let new =
                signature.get_or_insert_with(|| compute_visual_signature(width, height, image));
            if new.is_similar(&compute_visual_signature(w, h, &rgba)) {
                return Ok(Some((item, path)));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::fixture;
    use super::*;

    #[test]
    fn visual_thresholds_use_white_alpha_global_and_tile_error_and_direction() {
        let sig = |pixel: [u8; 4]| compute_visual_signature(1, 1, &pixel);
        let mut reference = sig([255, 255, 255, 255]);
        assert!(reference.is_similar(&sig([123, 0, 45, 0])));
        assert!(reference.is_similar(&sig([253, 253, 253, 255])));
        assert!(!reference.is_similar(&sig([252, 252, 252, 255])));
        reference.dhash = 3;
        let mut other = sig([255, 255, 255, 255]);
        assert!(reference.is_similar(&other));
        for y in 4..8 {
            for x in 8..12 {
                other.rgb[y * 16 + x] = [249; 3];
            }
        }
        assert!(reference.is_similar(&other));
        other.rgb[4 * 16 + 8][0] -= 1;
        assert!(!reference.is_similar(&other));
        reference.dhash = 7;
        assert!(!reference.is_similar(&sig([255, 255, 255, 255])));
    }

    #[test]
    fn phone_screenshot_transcode_is_quiet_but_local_edits_and_authority_are_preserved() {
        let store = fixture();
        let (w, h) = (1206, 2622);
        let capture = |pixels: &[u8], app, trust| {
            let hash = clipboard::compute_static_rgba_hash(w, h, pixels);
            store
                .upsert_image_snapshot(pixels, None, w, h, &hash, app, app, trust)
                .unwrap()
        };
        let mut pixels = [210_u8, 221, 232, 255].repeat((w * h) as usize);
        let UpsertImageOutcome::Inserted { id, .. } =
            capture(&pixels, "wetype_server.exe", SourceTrust::Relay)
        else {
            panic!()
        };
        let time = Local::now().timestamp_millis() - 30_000;
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE clips SET updated_at=?1 WHERE id=?2",
                params![time, id],
            )
            .unwrap();
        store.update_note(id, "保留备注").unwrap();
        for offset in (0..pixels.len()).step_by(4076) {
            pixels[offset] -= 1;
            pixels[offset + 1] += 1;
        }
        assert!(
            matches!(capture(&pixels, "GameViewer.exe", SourceTrust::Relay), UpsertImageOutcome::AbsorbedSilent{id: same} if same == id)
        );
        let old = store.get_by_id(id).unwrap().unwrap();
        assert_eq!(
            (old.updated_at, old.source_app.as_str()),
            (time, "wetype_server.exe")
        );
        assert!(
            matches!(capture(&pixels, "Weixin.exe", SourceTrust::Authoritative), UpsertImageOutcome::UpdatedVisible{id: same,..} if same == id)
        );
        let upgraded = store.get_by_id(id).unwrap().unwrap();
        assert_eq!(upgraded.source_app, "Weixin.exe");
        assert_eq!(upgraded.note, "保留备注");
        assert!(upgraded.updated_at > time && store.total_count() == 1);
        // 仅一处文字区域被替换，整图误差仍小，但单块已越界。
        for y in 50..160 {
            for x in 48..180 {
                if x % 20 < 12 {
                    let start = (y * w as usize + x) * 4;
                    pixels[start..start + 3].fill(0);
                }
            }
        }
        assert!(matches!(
            capture(&pixels, "GameViewer.exe", SourceTrust::Relay),
            UpsertImageOutcome::Inserted { .. }
        ));
        assert_eq!(store.total_count(), 2);
    }

    #[test]
    fn only_relays_match_near_current_images_and_never_merge_two_local_copies() {
        let store = fixture();
        let capture = |red, app, trust| {
            let pixels = [red, 187, 208, 255];
            let hash = clipboard::compute_static_rgba_hash(1, 1, &pixels);
            store
                .upsert_image_snapshot(&pixels, None, 1, 1, &hash, app, "", trust)
                .unwrap()
        };
        let local = SourceTrust::Authoritative;
        assert!(matches!(
            capture(42, "PixPin.exe", local),
            UpsertImageOutcome::Inserted { .. }
        ));
        assert!(matches!(
            capture(43, "Weixin.exe", local),
            UpsertImageOutcome::Inserted { .. }
        ));
        store
            .conn
            .lock()
            .unwrap()
            .execute("UPDATE clips SET updated_at=10", [])
            .unwrap();
        assert!(matches!(
            capture(44, "SyncClipboard", SourceTrust::Relay),
            UpsertImageOutcome::AbsorbedSilent { .. }
        ));
        store.upsert_text("newer item", "Weixin.exe").unwrap();
        assert!(matches!(
            capture(45, "SyncClipboard", SourceTrust::Relay),
            UpsertImageOutcome::Inserted { .. }
        ));
    }

    #[test]
    fn rich_and_files_relay_echoes_do_not_reorder_or_erase_payloads() {
        let store = fixture();
        let rich = "rich relay trigger";
        let paths = vec![r"D:\folder\sample.bin".into()];
        let text = store
            .upsert_text_full(
                rich,
                "Editor",
                "editor.exe",
                Some(b"<b>Hello</b>"),
                None,
                false,
            )
            .unwrap();
        let file = store
            .upsert_files_with_exe(&paths, "Explorer", "explorer.exe")
            .unwrap();
        store.upsert_text("newest item", "Editor").unwrap();
        let generation = Some(store.generation());
        let echo_text = || {
            store
                .upsert_text_full_at_generation(
                    rich,
                    "wetype_server.exe",
                    "",
                    None,
                    None,
                    false,
                    generation,
                )
                .unwrap()
        };
        let echo_file = || {
            store
                .upsert_files_with_exe_at_generation(&paths, "GameViewer.exe", "", generation)
                .unwrap()
        };
        for (age, mark) in [(240_000, false), (600_000, true)] {
            let now = Local::now().timestamp_millis() - age;
            store
                .conn
                .lock()
                .unwrap()
                .execute(
                    "UPDATE clips SET updated_at=?1 WHERE id IN (?2,?3)",
                    params![now, text, file],
                )
                .unwrap();
            if mark {
                for id in [text, file] {
                    clipboard::record_clip_writeback(
                        &store.get_by_id(id).unwrap().unwrap().hash,
                        true,
                    );
                }
            }
            assert_eq!((echo_text(), echo_file()), (None, None));
            for (id, source) in [(text, "Editor"), (file, "Explorer")] {
                let row = store.get_by_id(id).unwrap().unwrap();
                assert_eq!((row.updated_at, row.source_app.as_str()), (now, source));
            }
            assert_eq!(store.get_rich_payload(text).unwrap().0, b"<b>Hello</b>");
        }
    }
}
