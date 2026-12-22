use std::path::PathBuf;
use zeroize::Zeroize;

use litepaste_core::{
    clipboard::{self, ClipboardSnapshot},
    ocr::{self, OcrConfig, OcrEvent, OcrHandle},
    secrets, sound,
    storage::{AppSettings, Storage, UpsertImageOutcome},
    win_hooks,
};

fn protected(storage: &Storage) -> bool {
    win_hooks::is_maintenance_paused()
        || storage.is_degraded_fallback()
        || storage.is_policy_untrusted()
}

fn automatic_ocr(settings: &AppSettings) -> bool {
    settings.enable_ocr && (settings.ocr_backend != "openai_vision" || settings.ocr_vision_auto)
}

fn ocr_config(storage: &Storage, settings: &AppSettings) -> OcrConfig {
    let dir = storage
        .paths
        .config_dir
        .clone()
        .unwrap_or_else(|| storage.data_dir().join("config"));
    OcrConfig::from_settings(settings, dir)
}

pub fn update_ocr(ocr: &OcrHandle, settings: &AppSettings, storage: &Storage) {
    ocr.update_config(ocr_config(storage, settings));
}

const MANUAL: u64 = 1;

// 任务在队列等待期间切换引擎或远端地址时，不能改由新的服务处理旧截图。
fn request_tag(settings: &AppSettings, manual: bool) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    settings.ocr_backend.hash(&mut hash);
    if settings.ocr_backend == "openai_vision" {
        settings.ocr_vision_url.hash(&mut hash);
        settings.ocr_vision_model.hash(&mut hash);
    }
    (hash.finish() << 1) | u64::from(manual)
}

pub fn start_ocr(
    storage: Storage,
    settings: &AppSettings,
    report: impl Fn(u64, i64, Option<Result<(), String>>) + Send + 'static,
    self_test: impl Fn(String) + Send + 'static,
) -> OcrHandle {
    let current = storage.clone();
    ocr::spawn_ocr_supervisor(
        ocr_config(&storage, settings),
        move |generation, id, request| {
            let manual = request & MANUAL != 0;
            let cfg = current.load_settings();
            generation == current.generation()
                && !protected(&current)
                && request_tag(&cfg, manual) == request
                && (manual || (automatic_ocr(&cfg) && !win_hooks::is_capture_paused()))
                && current.get_by_id(id).ok().flatten().is_some_and(|clip| {
                    clip.kind == "image"
                        && (manual || (!clip.is_sensitive && clip.ocr_text.is_empty()))
                })
        },
        move |event| match event {
            OcrEvent::SelfTestFinished { summary } => self_test(summary),
            OcrEvent::ClipSucceeded {
                clip_id,
                generation,
                mut text,
                manual,
                request_id,
                ..
            } if storage.generation() == generation => {
                let settings = storage.load_settings();
                if protected(&storage) || request_tag(&settings, manual) != request_id {
                    report(
                        generation,
                        clip_id,
                        manual.then(|| Err("OCR 设置已变更，请重试".into())),
                    );
                    return;
                }
                if text.is_empty() {
                    report(generation, clip_id, Some(Err("图片中未识别到文字".into())));
                    return;
                }
                let policy = settings.secret_policy.as_str();
                let sensitive = policy != "off" && secrets::contains_secret(&text);
                let result = storage.store_ocr_result_classified(
                    clip_id, &mut text, generation, policy, manual, sensitive,
                );
                if sensitive {
                    text.zeroize();
                }
                report(
                    generation,
                    clip_id,
                    Some(match result {
                        Ok(_) if sensitive && policy == "skip" => {
                            Err("已按隐私策略跳过敏感识别结果".into())
                        }
                        Ok(_) => Ok(()),
                        Err(error) => Err(error),
                    }),
                );
            }
            OcrEvent::ClipFailed {
                generation,
                clip_id,
                error,
                ..
            } if storage.generation() == generation => {
                report(generation, clip_id, Some(Err(format!("OCR 失败：{error}"))));
            }
            OcrEvent::ClipSkipped {
                generation,
                request_id,
                clip_id,
            } if storage.generation() == generation => {
                report(
                    generation,
                    clip_id,
                    (request_id & MANUAL != 0).then(|| Err("OCR 已取消".into())),
                );
            }
            _ => {}
        },
    )
}

pub fn manual_ocr(
    storage: &Storage,
    settings: &AppSettings,
    ocr: &OcrHandle,
    id: i64,
) -> Result<(), String> {
    if protected(storage) {
        return Err("当前处于数据保护状态，无法识别".into());
    }
    let generation = storage.generation();
    let item = storage
        .get_by_id(id)?
        .filter(|item| item.kind == "image")
        .ok_or("未找到图片记录")?;
    let path = storage
        .resolve_image_source_path(&item)
        .ok_or("原图不存在或路径不受信任")?;
    crate::bridge::emit(crate::Msg::OcrStarted(generation, id));
    ocr.submit_manual(id, generation, path, request_tag(settings, true));
    Ok(())
}

/// 由 WinEvent::ClipboardChanged 调用。Win32 采集线程已按序列号和格式指纹过滤本机回写。
pub fn capture(storage: &Storage, settings: &AppSettings, ocr: &OcrHandle) -> Result<bool, String> {
    let generation = storage.generation();
    if win_hooks::is_capture_paused() || protected(storage) {
        return Ok(false);
    }
    let images = storage.data_dir().join("images");
    let Some(snapshot) = clipboard::read_clipboard_snapshot(&settings.excluded_apps, Some(&images))
    else {
        return Ok(false);
    };
    let changed = store_snapshot(storage, settings, generation, snapshot, |id, path| {
        crate::bridge::emit(crate::Msg::OcrStarted(generation, id));
        ocr.submit_auto(id, generation, path, request_tag(settings, false))
    })?;
    if changed && storage.generation() == generation {
        if settings.copy_sound {
            sound::play_copy_sound();
        }
        if settings.max_history > 0 || settings.retention_days > 0 {
            storage.prune_history(settings.max_history, settings.retention_days)?;
        }
    }
    Ok(changed)
}

fn store_snapshot(
    storage: &Storage,
    settings: &AppSettings,
    generation: u64,
    snapshot: ClipboardSnapshot,
    recognize: impl FnOnce(i64, PathBuf),
) -> Result<bool, String> {
    match snapshot {
        ClipboardSnapshot::Text {
            text,
            html,
            rtf,
            source_app,
            source_exe,
        } => {
            if settings.secret_policy == "skip"
                && secrets::contains_secret_in_payload(&text, html.as_deref(), rtf.as_deref())
            {
                return Ok(false);
            }
            return storage
                .upsert_text_full_at_generation(
                    &text,
                    &source_app,
                    &source_exe,
                    html.as_deref(),
                    rtf.as_deref(),
                    false,
                    Some(generation),
                )
                .map(|id| id.is_some());
        }
        ClipboardSnapshot::Files {
            paths,
            source_app,
            source_exe,
        } => {
            return storage
                .upsert_files_with_exe_at_generation(
                    &paths,
                    &source_app,
                    &source_exe,
                    Some(generation),
                )
                .map(|id| id.is_some());
        }
        ClipboardSnapshot::Image {
            rgba,
            raw_original,
            hash,
            trust,
            width,
            height,
            source_app,
            source_exe,
            ..
        } => {
            // 标记覆盖写回后用户已删除或清空原记录的情况。
            if trust != clipboard::SourceTrust::Authoritative
                && clipboard::check_clip_writeback(&hash).is_some()
            {
                return Ok(false);
            }
            match storage.upsert_image_snapshot_at_generation(
                rgba,
                raw_original
                    .as_ref()
                    .map(|(bytes, ext)| (bytes.as_slice(), *ext)),
                width,
                height,
                &hash,
                &source_app,
                &source_exe,
                trust,
                Some(generation),
            )? {
                UpsertImageOutcome::AbsorbedSilent { .. } => return Ok(false),
                UpsertImageOutcome::Inserted { id, need_ocr, .. }
                | UpsertImageOutcome::UpdatedVisible { id, need_ocr, .. } => {
                    if need_ocr && automatic_ocr(settings) {
                        let path = storage
                            .get_by_id(id)?
                            .filter(|item| !item.is_sensitive)
                            .and_then(|item| storage.resolve_image_source_path(&item));
                        if let Some(path) = path {
                            recognize(id, path);
                        }
                    }
                }
            }
        }
    }
    Ok(true)
}

enum Payload {
    Text(String),
    Rich(String, Vec<u8>, Vec<u8>),
    Image(PathBuf, String),
    Files(Vec<String>),
}

fn payload(storage: &Storage, id: i64, plain: bool) -> Result<Payload, String> {
    // 列表查询只带预览，写回时必须重新取完整正文。
    let item = storage.get_by_id(id)?.ok_or("记录已不存在")?;
    if plain {
        return Ok(Payload::Text(match item.kind.as_str() {
            "image" if item.ocr_text.trim().is_empty() => item.image_path,
            "image" => item.ocr_text,
            _ => item.content,
        }));
    }
    match item.kind.as_str() {
        "image" => {
            let path = storage
                .resolve_image_source_path(&item)
                .ok_or("原图不存在或路径不受信任")?;
            Ok(Payload::Image(path, item.hash))
        }
        "files" => {
            let paths = item
                .content
                .lines()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            Ok(Payload::Files(paths))
        }
        "text" if item.rich_flags != 0 => {
            let (html, rtf) = storage.get_rich_payload(id)?;
            Ok(Payload::Rich(item.content, html, rtf))
        }
        "text" => Ok(Payload::Text(item.content)),
        _ => Err("无法回填此记录".into()),
    }
}

pub fn write_clip(storage: &Storage, id: i64, plain: bool, touch: bool) -> Result<u32, String> {
    let generation = storage.generation();
    let data = payload(storage, id, plain)?;
    if generation != storage.generation() || win_hooks::is_maintenance_paused() {
        return Err("数据目录正在切换，请稍后重试".into());
    }
    let seq = match &data {
        Payload::Text(text) => clipboard::write_text_to_clipboard(text),
        Payload::Rich(text, html, rtf) => clipboard::write_rich_text_to_clipboard(
            text,
            (!html.is_empty()).then_some(html.as_slice()),
            (!rtf.is_empty()).then_some(rtf.as_slice()),
        ),
        Payload::Files(paths) => clipboard::write_files_to_clipboard(paths),
        Payload::Image(path, _) => clipboard::write_image_file_to_clipboard(path),
    }?;
    record_writeback(&data, touch);
    Ok(seq)
}

fn record_writeback(data: &Payload, touch: bool) {
    // 纯文本粘贴可能来自 OCR 或文件路径，必须按实际写入的内容计算。
    let hash = match data {
        Payload::Text(text) | Payload::Rich(text, ..) => {
            Storage::compute_kind_content_hash("text", text)
        }
        Payload::Files(paths) => Storage::compute_kind_content_hash("files", &paths.join("\n")),
        Payload::Image(_, hash) => hash.clone(),
    };
    clipboard::record_clip_writeback(&hash, touch);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(test: &str) -> Storage {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/service-tests")
            .join(format!(
                "{test}-{}-{}",
                std::process::id(),
                chrono::Utc::now().timestamp_nanos_opt().unwrap()
            ));
        Storage::open_at(root).unwrap()
    }

    #[test]
    fn rich_text_is_scanned_before_storage_and_retrieved_in_full() {
        let storage = fixture("rich");
        let text = "长正文".repeat(200);
        let html = b"<b>Authorization: Bearer short</b>";
        let rtf = br"{\rtf1 Hello}";
        let snapshot = || ClipboardSnapshot::Text {
            text: text.clone(),
            html: Some(html.to_vec()),
            rtf: Some(rtf.to_vec()),
            source_app: "test".into(),
            source_exe: String::new(),
        };
        let mut settings = AppSettings {
            secret_policy: "skip".into(),
            ..Default::default()
        };
        let capture = |cfg: &AppSettings| {
            store_snapshot(
                &storage,
                cfg,
                storage.generation(),
                snapshot(),
                |_, _| panic!(),
            )
            .unwrap()
        };
        assert!(!capture(&settings));
        assert_eq!(storage.total_count(), 0);
        settings.secret_policy = "mask".into();
        assert!(capture(&settings));
        let (rows, count) = storage
            .query_filtered("all", "text", 0, "updated", "", "", 1)
            .unwrap();
        assert_eq!(count, 1);
        assert!(!rows[0].is_sensitive);
        assert!(rows[0].content.is_empty());
        let id = rows[0].id;
        storage.update_note(id, "生产数据库密码").unwrap();
        assert!(
            matches!(payload(&storage, id, true).unwrap(), Payload::Text(value) if value == text)
        );
        assert!(matches!(payload(&storage, id, false).unwrap(),
            Payload::Rich(value, h, r) if value == text && h.as_slice() == html && r.as_slice() == rtf));
        storage.soft_delete(id).unwrap();
        assert!(payload(&storage, id, false).is_err());
    }

    #[test]
    fn writebacks_are_marked_by_actual_payload_and_relays_cannot_trigger_sound_or_ocr() {
        let store = fixture("all-writebacks");
        let content = "a pasted line";
        let rich = "rich pasted line";
        let files = vec![r"D:\Docs\pasted.pdf".to_owned()];
        let image = [61, 33, 100, 255];
        let image_hash = clipboard::compute_static_rgba_hash(1, 1, &image);
        let generation = store.generation();
        let ids = [
            store.upsert_text(content, "Original").unwrap(),
            store
                .upsert_text_full(rich, "Original", "", Some(b"<p>R</p>"), None, false)
                .unwrap(),
            store.upsert_files(&files, "Original").unwrap(),
            store
                .upsert_image(&image, None, 1, 1, "Original")
                .unwrap()
                .0,
        ];
        for id in ids {
            store.update_note(id, "only the label").unwrap();
            let original = store.get_by_id(id).unwrap().unwrap();
            record_writeback(&payload(&store, id, false).unwrap(), false);
            assert_eq!(clipboard::check_clip_writeback(&original.hash), Some(false));
        }
        let text_echo = |value: &str| ClipboardSnapshot::Text {
            text: value.into(),
            html: None,
            rtf: None,
            source_app: "SyncClipboard.exe".into(),
            source_exe: String::new(),
        };
        let echoes = [
            text_echo(content),
            text_echo(rich),
            ClipboardSnapshot::Files {
                paths: files.clone(),
                source_app: "GameViewer.exe".into(),
                source_exe: String::new(),
            },
            ClipboardSnapshot::Image {
                rgba: image.to_vec(),
                width: 1,
                height: 1,
                raw_original: None,
                is_animated: false,
                hash: image_hash,
                trust: clipboard::SourceTrust::Relay,
                source_app: "wetype_server.exe".into(),
                source_exe: String::new(),
            },
        ];
        let store_echo = |snapshot| {
            store_snapshot(
                &store,
                &AppSettings::default(),
                generation,
                snapshot,
                |_, _| panic!(),
            )
            .unwrap()
        };
        for snapshot in echoes {
            assert!(!store_echo(snapshot));
        }
        for id in ids {
            assert_eq!(store.get_by_id(id).unwrap().unwrap().source_app, "Original");
        }
        // 以纯文本粘贴文件列表时，返回的文本回声没有对应的 text 行。
        record_writeback(&payload(&store, ids[2], true).unwrap(), true);
        assert!(!store_echo(text_echo(&files[0])));
        assert_eq!(store.total_count(), 4);
    }

    #[test]
    fn file_list_rejects_stale_generation_and_preserves_paths() {
        let storage = fixture("files");
        let paths = vec![r"D:\资料\备忘录.txt".to_owned(), r"D:\a b.png".to_owned()];
        let capture = |generation| {
            store_snapshot(
                &storage,
                &AppSettings::default(),
                generation,
                ClipboardSnapshot::Files {
                    paths: paths.clone(),
                    source_app: "test".into(),
                    source_exe: String::new(),
                },
                |_, _| panic!(),
            )
        };
        assert!(capture(storage.generation() + 1).is_err());
        assert_eq!(storage.total_count(), 0);
        assert!(capture(storage.generation()).unwrap());
        let id = storage
            .query_filtered("all", "files", 0, "updated", "", "", 1)
            .unwrap()
            .0[0]
            .id;
        storage.set_item_sensitive(id, true).unwrap();
        assert!(
            matches!(payload(&storage, id, false).unwrap(), Payload::Files(files) if files == paths)
        );
        assert!(
            matches!(payload(&storage, id, true).unwrap(), Payload::Text(value) if value == paths.join("\n"))
        );
    }

    #[test]
    fn image_ocr_requires_vision_opt_in_and_plain_prefers_recognized_text() {
        let storage = fixture("image");
        let snapshot = || {
            clipboard::image_snapshot(
                ocr::generate_self_test_png(),
                "test".into(),
                String::new(),
                clipboard::SourceTrust::Authoritative,
            )
            .unwrap()
        };
        let mut settings = AppSettings {
            ocr_backend: "openai_vision".into(),
            ..Default::default()
        };
        assert!(!ocr_config(&storage, &settings).vision_auto);
        assert!(store_snapshot(
            &storage,
            &settings,
            storage.generation(),
            snapshot(),
            |_, _| panic!()
        )
        .unwrap());
        settings.ocr_vision_auto = true;
        assert!(automatic_ocr(&settings));
        let tag = request_tag(&settings, true);
        settings.ocr_vision_url = "https://example.invalid/vision".into();
        assert_ne!(tag, request_tag(&settings, true));
        settings.ocr_backend = "win_native".into();
        assert_ne!(tag, request_tag(&settings, true));
        let mut queued = None;
        assert!(store_snapshot(
            &storage,
            &settings,
            storage.generation(),
            snapshot(),
            |id, path| queued = Some((id, path))
        )
        .unwrap());
        let (id, path) = queued.unwrap();
        storage.update_note(id, "图片备注").unwrap();
        assert!(path.is_file());
        assert!(
            matches!(payload(&storage, id, false).unwrap(), Payload::Image(original, _) if original == path)
        );
        assert!(
            matches!(payload(&storage, id, true).unwrap(), Payload::Text(value) if std::path::Path::new(&value) == path)
        );
        storage.set_item_sensitive(id, true).unwrap();
        settings.ocr_backend = "openai_vision".into();
        assert!(
            matches!(payload(&storage, id, false).unwrap(), Payload::Image(original, _) if original == path)
        );
        assert!(store_snapshot(
            &storage,
            &settings,
            storage.generation(),
            snapshot(),
            |_, _| panic!("遮罩截图不能排入自动识别队列")
        )
        .unwrap());
        storage.update_ocr_text(id, "已识别").unwrap();
        assert!(
            matches!(payload(&storage, id, true).unwrap(), Payload::Text(value) if value == "已识别")
        );
    }
}
