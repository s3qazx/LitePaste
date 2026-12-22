use super::{tests::dib, *};
use crate::storage::{tests::fixture, Storage, UpsertImageOutcome};

#[test]
fn relay_names_and_image_directories_have_exact_boundaries() {
    for stem in [
        "SyncClipboard",
        "WeType",
        "wetype_server",
        "wetype_service",
        "WeTypeRenderer",
        "GameViewer",
        "kdeconnectd",
        "LocalSend",
        "PhoneExperienceHost",
        "CrossDeviceService",
        "ToDesk",
        "ToDesk_Service",
        "SunloginClient",
        "RustDesk",
        "AnyDesk",
        "scrcpy",
    ] {
        assert!(is_clipboard_relay_app(stem), "{stem}");
        assert!(is_clipboard_relay_app(&format!(r"D:\Tools\{stem}.EXE")));
    }
    for app in [
        "PixPin.exe",
        "Weixin.exe",
        "explorer.exe",
        "GameViewerTools.exe",
        "mywetype_server.exe",
        "",
    ] {
        assert!(!is_clipboard_relay_app(app), "{app}");
    }
    let portable = |len| {
        format!(
            "D:/Portable/AppData/File/2026/Image_{}.png",
            "a".repeat(len)
        )
    };
    assert!(is_ephemeral_clipboard_image(&portable(60)));
    assert!(!is_ephemeral_clipboard_image(&portable(59)));
    assert!(!is_ephemeral_clipboard_image(
        &portable(60).replace("Image_", "Photo_")
    ));
    assert!(!is_ephemeral_clipboard_image(
        &portable(60).replace("File", "Files")
    ));
    for name in ["WeType", "GameViewer"] {
        assert!(is_ephemeral_clipboard_image(&format!(
            "D:/Apps/{name}/cache/file.PNG"
        )));
        assert!(!is_ephemeral_clipboard_image(&format!(
            "D:/Apps/{name}2/file.png"
        )));
        assert!(!is_ephemeral_clipboard_image(&format!(
            "D:/Apps/{name}/file.pdf"
        )));
        assert!(!is_ephemeral_clipboard_image(&format!(
            "//server/share/{name}/file.png"
        )));
    }
}

#[test]
fn pixpin_dib_and_syncclipboard_shell_hdrop_share_one_image() {
    let store = fixture();
    let capture = |data: CapturedFormats, app: &str, expected| {
        let Some(ClipboardSnapshot::Image {
            rgba,
            raw_original,
            hash,
            width,
            height,
            trust,
            source_app,
            source_exe,
            ..
        }) = data.classify(None, app.into(), app.into(), expected, false)
        else {
            panic!("单图未进入图片处理：{app}");
        };
        assert_eq!(trust, expected);
        assert_eq!(rgba, [99, 41, 17, 255]);
        store
            .upsert_image_snapshot_at_generation(
                rgba,
                raw_original.as_ref().map(|(b, ext)| (b.as_slice(), *ext)),
                width,
                height,
                &hash,
                &source_app,
                &source_exe,
                trust,
                Some(store.generation()),
            )
            .unwrap()
    };
    let original = CapturedFormats {
        dib: Some(dib(1, &[17, 41, 99, 255])),
        ..Default::default()
    };
    let UpsertImageOutcome::Inserted { id, .. } =
        capture(original, "PixPin.exe", SourceTrust::Authoritative)
    else {
        panic!("截图未写入");
    };
    let before = store.get_by_id(id).unwrap().unwrap();

    // 无缓存目录特征、无位图格式，仅中继来源、CF_HDROP 和 Shell IDList Array。
    let path = store.data_dir().join("sample.png");
    image::RgbaImage::from_pixel(1, 1, image::Rgba([99, 41, 17, 255]))
        .save(&path)
        .unwrap();
    let bytes = hdrop_bytes(&[path.to_string_lossy().into_owned()]);
    let echo = CapturedFormats {
        paths: read_hdrop_files(&bytes).unwrap(),
        shell: true,
        ..Default::default()
    };
    assert!(
        matches!(capture(echo, "SyncClipboard.exe", SourceTrust::Relay),
        UpsertImageOutcome::AbsorbedSilent { id: same } if same == id)
    );
    assert_eq!(store.total_count(), 1);
    let row = store.get_by_id(id).unwrap().unwrap();
    assert_eq!(row.kind, "image");
    assert_eq!(row.source_app, "PixPin.exe");
    assert_eq!(row.source_exe, before.source_exe);
    assert_eq!(row.updated_at, before.updated_at);
}

#[test]
fn missing_relay_shell_image_requires_a_decodable_bitmap() {
    let store = fixture();
    for path in ["WeType/ClipboardTmp/1797907789974_d.png", "ordinary.png"] {
        let name = store.data_dir().join(path).to_string_lossy().into_owned();
        let formats = || CapturedFormats {
            paths: vec![name.clone()],
            plain: Some(name.clone()),
            shell: true,
            effect: Some(2),
            ..Default::default()
        };
        let read = |fallback| {
            formats().classify_with_fallback(
                None,
                "SyncClipboard.exe".into(),
                String::new(),
                SourceTrust::Relay,
                false,
                || fallback,
            )
        };
        assert!(read(None).is_none());
        assert!(read(Some(vec![0; 40])).is_none());
        assert!(matches!(
            read(Some(dib(1, &[3, 2, 1, 255]))),
            Some(ClipboardSnapshot::Image {
                trust: SourceTrust::Relay,
                ..
            })
        ));
    }
    assert_eq!(store.total_count(), 0);
}

#[test]
fn cache_images_override_text_and_cut_flags_but_explorer_files_stay_files() {
    let dir = fixture().data_dir();
    let portable = format!("AppData/File/Image_{}.png", "a".repeat(64));
    for (path, source) in [
        ("WeType/shot.png", "WeType"),
        ("GameViewer/shot.png", "GameViewer"),
        (portable.as_str(), "SyncClipboard"),
    ] {
        let shot = CapturedFormats {
            paths: vec![dir.join(path).to_string_lossy().into_owned()],
            plain: Some("路径说明".into()),
            effect: Some(2),
            dib: Some(dib(1, &[3, 2, 1, 255])),
            ..Default::default()
        };
        assert!(
            matches!(shot.classify(None, "editor.exe".into(), "editor.exe".into(),
            SourceTrust::FallbackForeground, true),
            Some(ClipboardSnapshot::Image { trust: SourceTrust::Relay, source_app, source_exe, .. })
            if source_app == source && source_exe.is_empty())
        );
    }
    let image = dir.join("managed.png");
    image::RgbaImage::from_pixel(1, 1, image::Rgba([7, 8, 9, 255]))
        .save(&image)
        .unwrap();
    let shot = CapturedFormats {
        paths: vec![image.to_string_lossy().into_owned()],
        shell: true,
        ..Default::default()
    };
    assert!(matches!(
        shot.classify(Some(&dir), "Weixin.exe".into(), String::new(), SourceTrust::Authoritative, false),
        Some(ClipboardSnapshot::Image { source_app, .. }) if source_app == "Weixin.exe"
    ));
    for paths in [
        vec![r"project\ordinary.png"],
        vec![r"project\a.png", r"project\b.png"],
        vec![r"project\WeType\file.txt"],
        vec![r"\\server\share\GameViewer\photo.png"],
    ] {
        let data = CapturedFormats {
            paths: paths.into_iter().map(str::to_owned).collect(),
            shell: true,
            ..Default::default()
        };
        assert!(matches!(
            data.classify(
                None,
                "explorer.exe".into(),
                String::new(),
                SourceTrust::Authoritative,
                false
            ),
            Some(ClipboardSnapshot::Files { .. })
        ));
    }
}

#[test]
fn relay_of_written_file_is_suppressed_before_reclassifying_as_pixels() {
    let path = fixture().data_dir().join("written.png");
    image::RgbaImage::from_pixel(1, 1, image::Rgba([6, 4, 8, 255]))
        .save(&path)
        .unwrap();
    let name = path.to_string_lossy().into_owned();
    let classify = |app: &str, trust| {
        CapturedFormats {
            paths: vec![name.clone()],
            shell: true,
            ..Default::default()
        }
        .classify(None, app.into(), String::new(), trust, false)
    };
    assert!(matches!(
        classify("SyncClipboard.exe", SourceTrust::Relay),
        Some(ClipboardSnapshot::Image { .. })
    ));
    let hash = Storage::compute_kind_content_hash("files", &name);
    record_clip_writeback(&hash, false);
    assert!(classify("SyncClipboard.exe", SourceTrust::Relay).is_none());
    assert!(classify("wetype_server.exe", SourceTrust::Relay).is_none());
    assert_eq!(check_clip_writeback(&hash), Some(false));

    let ordinary = r"project\unrelated.png";
    record_clip_writeback(
        &Storage::compute_kind_content_hash("files", ordinary),
        false,
    );
    let data = CapturedFormats {
        paths: vec![ordinary.into()],
        shell: true,
        ..Default::default()
    };
    assert!(matches!(
        data.classify(
            None,
            "explorer.exe".into(),
            String::new(),
            SourceTrust::Authoritative,
            false
        ),
        Some(ClipboardSnapshot::Files { .. })
    ));
}

#[test]
fn clip_writebacks_expire_independently_after_sixty_seconds() {
    let mut guard = WritebackGuard::default();
    let start = Instant::now();
    let after = |s| start + Duration::from_secs(s);
    guard.record_clip("a", true, start);
    guard.record_clip("b", false, after(2));
    guard.record_clip("c", true, after(4));
    guard.record_clip("c", false, after(10));
    assert_eq!(guard.check_clip("a", after(59)), Some(true));
    assert_eq!(guard.check_clip("b", after(59)), Some(false));
    assert_eq!(guard.check_clip("a", after(60)), None);
    assert_eq!(guard.check_clip("b", after(62)), None);
    assert_eq!(guard.check_clip("c", after(69)), Some(false));
    assert_eq!(guard.check_clip("c", after(70)), None);
}
