//! 诊断事件只接受固定类别和数字，不记录异常正文、用户路径或剪贴板数据。
use crate::storage::{configured_root, previous_dir, search_complete, writable_root};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const LIMIT: u64 = 512 * 1024;
static CONFIG: OnceLock<PathBuf> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());

fn append(config_dir: &Path, row: &Value, crash: bool) -> std::io::Result<()> {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = config_dir.join("diagnostics");
    if crate::fs_guard::is_reparse_or_symlink(config_dir).unwrap_or(true)
        || crate::fs_guard::is_reparse_or_symlink(&dir).unwrap_or(true)
    {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "诊断目录包含重解析点"));
    }
    fs::create_dir_all(&dir)?;
    crate::fs_guard::ensure_dir_not_reparse(&dir, "诊断目录")
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "诊断目录包含重解析点"))?;
    let mut line = row.to_string();
    line.push('\n');
    if crash {
        let crash_path = dir.join("crash-summary.json");
        if crate::fs_guard::is_reparse_or_symlink(&crash_path).unwrap_or(true) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "崩溃摘要包含重解析点"));
        }
        fs::write(crash_path, &line)?;
    }
    let file = dir.join("events.jsonl");
    if crate::fs_guard::is_reparse_or_symlink(&file).unwrap_or(true) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "诊断日志包含重解析点"));
    }
    if fs::metadata(&file).is_ok_and(|m| m.len() + line.len() as u64 > LIMIT) {
        let rotated = dir.join("events.1.jsonl");
        if crate::fs_guard::is_reparse_or_symlink(&rotated).unwrap_or(true) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "轮转诊断日志包含重解析点"));
        }
        fs::rename(&file, rotated)?;
    }
    fs::OpenOptions::new().create(true).append(true).open(file)?.write_all(line.as_bytes())
}

fn label(s: &str) -> &str {
    match s {
        "storage" | "backup" | "cleanup" | "busy" | "quarantine" | "corrupt" |
        "fallback" | "unavailable" | "tombstone_untrusted" | "traversal" | "non_managed" |
        "blocked" | "orphan" | "marker_busy" | "relocation" | "recovery_pending" |
        "deferred_cleanup_err" | "policy_commit" | "untrusted" | "stage_busy" |
        "ingest" | "query" | "failed" | "panic" | "rust_panic" | "win_hooks" | "autostart" => s,
        _ => "other",
    }
}

fn event_counts(config: &Path) -> std::collections::BTreeMap<String, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for name in ["events.jsonl", "events.1.jsonl"] {
        let Ok(file) = fs::File::open(config.join("diagnostics").join(name)) else { continue };
        let mut data = String::new();
        if file.take(LIMIT).read_to_string(&mut data).is_err() { continue; }
        for line in data.lines() {
            let Ok(row) = serde_json::from_str::<Value>(line) else { continue };
            let key = ["component", "event", "code"].map(|k| label(row[k].as_str().unwrap_or_default())).join("/");
            *counts.entry(key).or_default() += 1;
        }
    }
    counts
}

pub fn record_event(config_dir: &Path, component: &str, event: &str, code: &str, detail_num: i64) {
    let _ = append(config_dir, &json!({
        "timestamp": chrono::Utc::now().timestamp_millis(), "version": VERSION,
        "component": label(component), "event": label(event), "code": label(code), "detail_num": detail_num,
    }), false);
}

pub fn event(component: &str, name: &str, code: &str, detail_num: i64) {
    if let Some(dir) = CONFIG.get() {
        record_event(dir, component, name, code, detail_num);
    }
}

fn safe_thread(name: &str) -> &str {
    match name {
        "main" | "litepaste-ingest" | "litepaste-win32" | "litepaste-thumb" | "litepaste-probe" | "litepaste-preview" |
        "litepaste-ocr" | "litepaste-ocr-pipe" => name,
        _ => "unnamed",
    }
}

fn safe_location(file: &str, line: u32, column: u32) -> String {
    let name = file.rsplit(['/', '\\']).next().unwrap_or_default();
    let source = match name {
        "main.rs" | "storage.rs" | "diagnostics.rs" | "backup.rs" | "secrets.rs" |
        "vision.rs" | "worker.rs" | "win_native.rs" | "mod.rs" | "model_dir.rs" |
        "ort_ffi.rs" | "ppocr.rs" | "win_hooks.rs" | "clipboard.rs" | "sound.rs" |
        "updater.rs" | "drag_out.rs" | "content.rs" | "icon.rs" | "fs_guard.rs" |
        "runtime_state.rs" | "view_model.rs" | "card_assets.rs" | "shortcuts.rs" => name,
        _ => "external",
    };
    format!("{source}:{line}:{column}")
}

fn crash_row(thread: &str, location: String) -> Value {
    json!({"timestamp": chrono::Utc::now().timestamp_millis(), "version": VERSION,
           "thread": safe_thread(thread), "location": location, "event": "panic", "code": "rust_panic"})
}

pub fn install_panic_hook(config_dir: PathBuf) {
    if CONFIG.set(config_dir).is_err() { return; }
    std::panic::set_hook(Box::new(|info| {
        let location = info.location().map_or_else(|| safe_location("", 0, 0),
            |loc| safe_location(loc.file(), loc.line(), loc.column()));
        let row = crash_row(std::thread::current().name().unwrap_or_default(), location);
        if let Some(dir) = CONFIG.get() { let _ = append(dir, &row, true); }
    }));
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn redact_path_for_diag(path: &Path) -> String {
    let path = path.to_string_lossy().replace('/', "\\");
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    let mut best = None;
    for name in ["TEMP", "LOCALAPPDATA", "APPDATA", "USERPROFILE"] {
        let Ok(prefix) = std::env::var(name) else { continue; };
        let prefix = prefix.replace('/', "\\");
        let prefix = prefix.trim_end_matches('\\');
        if !prefix.is_empty() && path.get(..prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix))
            && (path.len() == prefix.len() || path[prefix.len()..].starts_with('\\'))
            && best.is_none_or(|(len, _)| prefix.len() > len) {
            best = Some((prefix.len(), name));
        }
    }
    best.map_or_else(|| path.to_owned(), |(len, name)| format!("%{name}%{}", &path[len..]))
}

// 即使摘要文件被外部替换，也只回显经过验证的固定字段。
fn last_crash(config: &Path) -> Option<Value> {
    let file = fs::File::open(config.join("diagnostics/crash-summary.json")).ok()?;
    let row: Value = serde_json::from_reader(file.take(4096)).ok()?;
    let mut loc = row["location"].as_str()?.rsplitn(3, ':');
    let col = loc.next()?.parse().ok()?;
    let line = loc.next()?.parse().ok()?;
    let version = row["version"].as_str()?;
    if version.len() > 32 || !version.bytes().all(|b| b.is_ascii_digit() || b == b'.') { return None; }
    Some(json!({"timestamp": row["timestamp"].as_i64()?, "version": version, "event":"panic",
        "thread": safe_thread(row["thread"].as_str()?), "location": safe_location(loc.next()?, line, col)}))
}

pub struct DiagnosticSummary {
    pub version: &'static str,
    pub portable: bool,
    pub data_root: &'static str,
    pub database_exists: bool,
    pub size: &'static str,
    pub quick_check: &'static str,
    pub search_complete: Option<bool>,
    pub previous: bool,
    pub quarantined: bool,
    pub runtime: bool,
    pub models: bool,
    pub crash: Option<Value>,
    pub events: std::collections::BTreeMap<String, usize>,
}

// 无活动 WAL 时使用 immutable，避免只读连接也创建 -wal / -shm。
fn inspect_database(db: &Path) -> rusqlite::Result<Connection> {
    if !crate::fs_guard::is_regular_non_reparse_file(db) {
        return Err(rusqlite::Error::InvalidPath(db.to_owned()));
    }
    let wal = db.with_file_name("litepaste.db-wal");
    let shm = db.with_file_name("litepaste.db-shm");
    if crate::fs_guard::is_reparse_or_symlink(&wal).unwrap_or(true)
        || crate::fs_guard::is_reparse_or_symlink(&shm).unwrap_or(true)
    {
        return Err(rusqlite::Error::InvalidPath(db.to_owned()));
    }
    if wal.metadata().is_ok_and(|m| m.len() > 0) {
        if !crate::fs_guard::is_regular_non_reparse_file(&shm) {
            return Err(rusqlite::Error::InvalidPath(db.to_owned()));
        }
        return Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY);
    }
    let path = db.to_string_lossy();
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path).replace('\\', "/")
        .replace('%', "%25").replace('?', "%3F").replace('#', "%23");
    Connection::open_with_flags(
        format!("file:///{path}?immutable=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn collect_preopen_diagnostics(bootstrap_dir: &Path, config_dir: &Path, portable: bool) -> String {
    // 诊断只核对迁移状态和卷身份，不触发启动时的目录恢复。
    let (root, status) = if crate::backup::relocation_blocks_startup(bootstrap_dir) {
        (None, "目录迁移状态待恢复")
    } else {
        match configured_root(bootstrap_dir) {
            Ok(None) => (Some(bootstrap_dir.to_owned()), "未配置自定义目录"),
            Ok(Some(path)) if !path.is_absolute() => (None, "自定义目录不可达或无写权限"),
            Ok(Some(path)) if !crate::backup::verify_configured_root_volume(bootstrap_dir, &path) => {
                (None, "自定义目录卷身份不匹配或不可用")
            }
            Ok(Some(path)) if writable_root(&path) => (Some(path), "自定义目录正常可写"),
            Ok(Some(path)) => (Some(path), "自定义目录不可达或无写权限"),
            Err(_) => (None, "自定义目录不可达或无写权限"),
        }
    };
    let db = root.as_ref().map(|r| r.join("litepaste.db"));
    let size = db.as_ref().and_then(|p| p.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len());
    let conn = db.as_ref().filter(|_| size.is_some()).and_then(|p| inspect_database(p).ok());
    let ocr = std::env::current_exe().ok().and_then(|p| p.parent().map(|dir| dir.join("ocr")));
    let nonempty = |p: &Path| p.metadata().is_ok_and(|m| m.is_file() && m.len() > 0);
    let summary = DiagnosticSummary {
        version: VERSION, portable, data_root: status, database_exists: size.is_some(),
        size: match size {
            None => "unknown", Some(0) => "empty", Some(1..=1048575) => "<1 MiB",
            Some(1048576..=104857599) => "1-100 MiB", Some(_) => ">=100 MiB",
        },
        quick_check: match conn.as_ref().map(|c| c.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))) {
            Some(Ok(s)) if s == "ok" => "ok",
            Some(_) => "failed",
            None if size.is_some() => "unavailable",
            None => "not_checked",
        },
        search_complete: conn.as_ref().and_then(|c| search_complete(c).ok()),
        previous: root.as_ref().is_some_and(|r| previous_dir(r).is_dir()),
        quarantined: root.as_ref().and_then(|r| fs::read_dir(r).ok()).is_some_and(|mut entries|
            entries.any(|e| e.is_ok_and(|v| v.file_name().to_string_lossy().starts_with("litepaste.db.corrupt-")))),
        runtime: ocr.as_ref().is_some_and(|dir| nonempty(&dir.join("onnxruntime.dll"))),
        models: ocr.is_some_and(|dir| crate::ocr::model_dir::resolve_model_dir(&dir.join("models/ppocr-v5-mobile"))
            .is_ok_and(|pack| nonempty(&pack.det_path) && nonempty(&pack.rec_path) && pack.dict_path.as_deref().is_some_and(nonempty))),
        crash: last_crash(config_dir), events: event_counts(config_dir),
    };
    json!({
        "version":summary.version, "portable":summary.portable, "data_root":summary.data_root,
        "database_exists":summary.database_exists, "size":summary.size, "quick_check":summary.quick_check,
        "clips_fts_and_triggers":summary.search_complete, "bak_prev":summary.previous, "corrupt":summary.quarantined,
        "onnxruntime":summary.runtime, "ppocr_v5_mobile":summary.models, "last_crash":summary.crash, "event_counts":summary.events,
    }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_event_counts_revalidate_untrusted_fields() {
        let root = crate::storage::tests::fixture().data_dir();
        record_event(&root, "storage", "tombstone_untrusted", "traversal", 1);
        append(&root, &json!({"component":"secret","event":"private","code":"C:/private"}), false).unwrap();
        let counts = event_counts(&root);
        assert_eq!(counts["storage/tombstone_untrusted/traversal"], 1);
        assert_eq!(counts["other/other/other"], 1);
        assert_eq!(safe_location("private/fs_guard.rs", 1, 2), "fs_guard.rs:1:2");
    }

    #[test]
    fn bounded_log_and_safe_crash_fields() {
        let root = crate::storage::tests::fixture().data_dir();
        let dir = root.join("diagnostics");
        let row = crash_row("private-token", safe_location(r"C:\Users\private-token\main.rs", 2, 4));
        append(&root, &row, true).unwrap();
        assert_eq!(last_crash(&root).unwrap()["location"], "main.rs:2:4");
        assert!(!fs::read_to_string(dir.join("events.jsonl")).unwrap().contains("private-token"));
        for _ in 0..2 {
            fs::write(dir.join("events.jsonl"), vec![b' '; LIMIT as usize]).unwrap();
            record_event(&root, "private-token", "cleanup", "busy", 1);
            assert_eq!(dir.join("events.1.jsonl").metadata().unwrap().len(), LIMIT);
        }
        let log = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert!(!log.contains("private-token"));
        assert_eq!(serde_json::from_str::<Value>(&log).unwrap()["detail_num"], 1);
    }

    #[test]
    fn preopen_is_read_only_and_never_reports_user_data() {
        let store = crate::storage::tests::fixture();
        let root = store.data_dir();
        store.upsert_text("hidden-clip", "hidden-source").unwrap();
        drop(store);
        fs::create_dir(previous_dir(&root)).unwrap();
        fs::write(root.join("litepaste.db.corrupt-1"), []).unwrap();
        let raw = collect_preopen_diagnostics(&root, &root, true);
        let data: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(data["quick_check"], "ok");
        assert_eq!(data["clips_fts_and_triggers"], true);
        assert_eq!(data["bak_prev"], true);
        assert_eq!(data["corrupt"], true);
        assert!(!raw.contains("hidden-") && !root.join("litepaste.db-shm").exists());
        fs::write(root.join("data_root.txt"), root.join("absent").to_string_lossy().as_bytes()).unwrap();
        let missing = collect_preopen_diagnostics(&root, &root, false);
        assert!(missing.contains("自定义目录不可达或无写权限"));
        assert!(!root.join("absent").exists());
    }

    #[test]
    fn volume_mismatch_skips_wrong_disk_database_in_diagnostics() {
        use crate::fs_guard::normalize_local_key;
        use crate::backup::{DATA_ROOT_VOLUME_FILE, VOLUME_SERIAL_OVERRIDE};

        struct ResetProbe;
        impl Drop for ResetProbe {
            fn drop(&mut self) {
                VOLUME_SERIAL_OVERRIDE.set(None);
            }
        }
        let _reset = ResetProbe;
        let store = crate::storage::tests::fixture();
        let source = store.data_dir();
        store.upsert_text("private", "Editor").unwrap();
        drop(store);
        let boot = source.parent().unwrap();
        let custom = boot.join("usb");
        // 在隔离的引导目录中构造迁移完成后的指针和卷凭证。
        VOLUME_SERIAL_OVERRIDE.set(Some(|_| Some(0x1111_2222)));
        fs::rename(&source, &custom).unwrap();
        let receipt = json!({
            "v": 1, "boot": normalize_local_key(boot), "root": normalize_local_key(&custom),
            "volume_serial": 0x1111_2222_u32,
        });
        let sealed = crate::secrets::dpapi_seal_local_receipt(&serde_json::to_vec(&receipt).unwrap()).unwrap();
        fs::write(boot.join(DATA_ROOT_VOLUME_FILE), sealed).unwrap();
        fs::write(boot.join("data_root.txt"), custom.to_string_lossy().as_bytes()).unwrap();
        assert!(crate::backup::verify_configured_root_volume(boot, &custom));
        assert!(writable_root(&custom));
        assert!(custom.join("litepaste.db").is_file());
        let entries = || fs::read_dir(&custom).unwrap()
            .map(|entry| entry.unwrap().file_name()).collect::<std::collections::BTreeSet<_>>();
        let before = entries();
        let diagnose = || serde_json::from_str::<Value>(&collect_preopen_diagnostics(boot, boot, false)).unwrap();

        VOLUME_SERIAL_OVERRIDE.set(Some(|_| Some(0x9999_8888)));
        let report = diagnose();
        assert_eq!(report["data_root"], "自定义目录卷身份不匹配或不可用");
        assert_eq!(report["database_exists"], false);
        assert_eq!(report["quick_check"], "not_checked");
        assert!(report["clips_fts_and_triggers"].is_null());
        assert_eq!(entries(), before);

        VOLUME_SERIAL_OVERRIDE.set(Some(|_| Some(0x1111_2222)));
        let report = diagnose();
        assert_eq!(report["data_root"], "自定义目录正常可写");
        assert_eq!(report["database_exists"], true);
        assert_eq!(report["quick_check"], "ok");
        assert_eq!(report["clips_fts_and_triggers"], true);
        assert_eq!(entries(), before);
    }

    #[test]
    fn pending_relocation_skips_even_the_default_database_in_diagnostics() {
        let boot = crate::storage::tests::fixture().data_dir();
        let journal = json!({
            "v": 1, "boot": crate::fs_guard::normalize_local_key(&boot),
            "target_root": boot.with_file_name("usb"), "mode": "create", "phase": "committing",
        });
        let sealed = crate::secrets::dpapi_seal_local_receipt(&serde_json::to_vec(&journal).unwrap()).unwrap();
        fs::write(boot.join("data_root.pending.dpapi"), sealed).unwrap();
        assert!(boot.join("litepaste.db").is_file());
        let report: Value = serde_json::from_str(&collect_preopen_diagnostics(&boot, &boot, false)).unwrap();
        assert_eq!(report["data_root"], "目录迁移状态待恢复");
        assert_eq!(report["database_exists"], false);
        assert_eq!(report["quick_check"], "not_checked");
        assert!(report["clips_fts_and_triggers"].is_null());
    }

    #[test]
    fn redact_longest_path_prefix() {
        let temp = PathBuf::from(std::env::var_os("TEMP").unwrap());
        assert_eq!(redact_path_for_diag(&temp.join("file")), r"%TEMP%\file");
    }

    #[test]
    fn panic_hook_ignores_dynamic_payload_in_isolated_process() {
        const CHILD: &str = "LITEPASTE_TEST_PANIC_DIR";
        if let Some(root) = std::env::var_os(CHILD) {
            install_panic_hook(root.into());
            let _ = std::panic::catch_unwind(|| std::panic::panic_any(String::from("private-panic-text")));
            return;
        }
        let root = crate::storage::tests::fixture().data_dir();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "diagnostics::tests::panic_hook_ignores_dynamic_payload_in_isolated_process"])
            .env(CHILD, &root).output().unwrap();
        assert!(output.status.success());
        for file in ["events.jsonl", "crash-summary.json"] {
            let raw = fs::read_to_string(root.join("diagnostics").join(file)).unwrap();
            assert!(!raw.contains("private-panic-text"));
            let row: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(row["code"], "rust_panic");
            assert!(row["location"].as_str().unwrap().starts_with("diagnostics.rs:"));
        }
    }

    #[test]
    fn custom_root_health_and_sanitized_last_crash() {
        let root = crate::storage::tests::fixture().data_dir();
        let bootstrap = root.parent().unwrap();
        fs::write(bootstrap.join("data_root.txt"), root.to_string_lossy().as_bytes()).unwrap();
        let mut row = crash_row("main", safe_location("main.rs", 30, 2));
        row["thread"] = json!("private-thread");
        row["payload"] = json!("private-payload");
        append(bootstrap, &row, true).unwrap();
        let text = collect_preopen_diagnostics(bootstrap, bootstrap, false);
        assert!(!text.contains("private-"));
        let report: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["data_root"], "自定义目录正常可写");
        assert_eq!(report["quick_check"], "ok");
        assert_eq!(report["last_crash"]["thread"], "unnamed");
    }

    #[test]
    fn inspect_database_handles_uri_special_chars_and_active_wal() {
        let base = crate::storage::tests::fixture().data_dir();
        let tricky = base.join("dir%20#1");
        let store = crate::storage::Storage::open_at(tricky.clone()).unwrap();
        store.upsert_text("hello", "Editor").unwrap();
        let report_wal: Value =
            serde_json::from_str(&collect_preopen_diagnostics(&tricky, &tricky, true)).unwrap();
        assert_eq!(report_wal["quick_check"], "ok");
        drop(store);
        let report_imm: Value =
            serde_json::from_str(&collect_preopen_diagnostics(&tricky, &tricky, true)).unwrap();
        assert_eq!(report_imm["quick_check"], "ok");
    }
}
