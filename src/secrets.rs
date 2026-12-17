use std::fs;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const OCR_KEY_FILE: &str = "ocr_api_key.dpapi";
const MACHINE_POLICY_FILE: &str = "machine_policy.dpapi";
const MACHINE_POLICY_STAGED_FILE: &str = "machine_policy.staged.dpapi";
const LEGACY_POLICY_ROLLBACK_FILE: &str = "machine_policy.rollback.dpapi";
pub(crate) const POLICY_DB_INSTANCE_KEY: &str = "__db_instance_id";
pub(crate) const POLICY_TX_ANCHOR_KEY: &str = "__policy_tx_id";
static SECRET_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) enum MachinePolicyLoad {
    NotInitialized,
    Loaded(std::collections::BTreeMap<String, String>),
}

/// 只有真实主库的锚点才能裁决预写事务。临时回退库和读取失败均视为未知。
pub(crate) enum PolicyAnchorState {
    Known {
        db_root: String,
        db_instance_id: Option<String>,
        tx_id: Option<String>,
        reconnect: bool,
    },
    Unknown,
}

impl PolicyAnchorState {
    pub(crate) fn known(root: &Path, db_instance_id: Option<String>, tx_id: Option<String>) -> Self {
        Self::Known {
            db_root: crate::backup::normalize_local_key(root),
            db_instance_id,
            tx_id,
            reconnect: false,
        }
    }

    pub(crate) fn for_reconnect(mut self) -> Self {
        if let Self::Known { reconnect, .. } = &mut self {
            *reconnect = true;
        }
        self
    }
}

/// 在受保护配置目录内使用独占 `create_new(true)` 创建不可预测临时文件并原子替换目标文件（绝不回退到覆盖式 `File::create`，彻底阻断符号链接截断攻击）
pub(crate) fn write_exclusive_temp_and_replace(
    dir: &Path,
    stem: &str,
    target: &Path,
    bytes: &[u8],
) -> Result<(), String> {
    use std::io::Write;
    use std::os::windows::fs::MetadataExt;
    fs::create_dir_all(dir).map_err(|e| format!("创建安全目录失败: {e}"))?;
    let dir_meta = fs::symlink_metadata(dir).map_err(|e| format!("读取安全目录元数据失败: {e}"))?;
    if !dir_meta.is_dir()
        || dir_meta.file_type().is_symlink()
        || (dir_meta.file_attributes() & 0x0400) != 0
    {
        return Err("安全目录不是普通目录或包含重解析点".into());
    }
    match fs::symlink_metadata(target) {
        Ok(m) => {
            if !m.is_file() || m.file_type().is_symlink() || (m.file_attributes() & 0x0400) != 0 {
                return Err("目标安全文件包含符号链接、重解析点或异常类型".into());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("校验目标安全文件元数据失败: {e}")),
    }
    let pid = std::process::id();
    let mut created = None;
    for attempt in 0..32u64 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let seq = SECRET_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nonce = nanos
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(seq.rotate_left(17))
            .wrapping_add(attempt);
        let candidate = dir.join(format!(".{stem}.{pid}.{nonce:016x}.tmp"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => {
                created = Some((candidate, f));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("独占创建安全临时文件失败: {e}")),
        }
    }
    let Some((tmp, mut f)) = created else {
        return Err("安全目录存在持续同名冲突，已拒绝写入".into());
    };
    if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(format!("写入安全临时文件失败: {e}"));
    }
    drop(f);
    atomic_replace_file(&tmp, target).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

fn encode_policy_payload(
    map: &std::collections::BTreeMap<String, String>,
) -> Result<Vec<u8>, String> {
    let payload = Zeroizing::new(
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "policy": map,
        }))
        .map_err(|e| format!("序列化本机权威策略失败: {e}"))?,
    );
    dpapi_protect(&payload)
}

fn parse_policy_map_from_value(
    parsed: &serde_json::Value,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let Some(obj) = parsed.get("policy").and_then(|v| v.as_object()) else {
        return Err("本机权威策略结构缺失".into());
    };
    let mut map = std::collections::BTreeMap::new();
    for (k, v) in obj {
        let Some(s) = v.as_str() else {
            return Err("本机权威策略包含非字符串键值".into());
        };
        map.insert(k.clone(), s.to_owned());
    }
    Ok(map)
}

/// 根据 SQLite 主库唯一原子提交锚点 (`__policy_tx_id`) 精确裁决任何遗留的 `machine_policy.staged.dpapi`：
/// - 若 SQLite 已提交匹配的 `tx_id`：确定性前滚（将 staged 策略晋升为正式 `machine_policy.dpapi` 并移除 staged），绝不回滚用户已成功提交的隐私规则；
/// - 若 SQLite 未提交该 `tx_id`：确定性回滚（正式 `machine_policy.dpapi` 从未被改动，直接移除未提交的 staged）；
/// - 若锚点状态未知 (`PolicyAnchorState::Unknown`) 或 staged 文件损坏/重解析点：严格失败闭锁返回 `Err`。
fn reconcile_staged_machine_policy(
    config_dir: &Path,
    anchor: &PolicyAnchorState,
) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    let legacy_rb = config_dir.join(LEGACY_POLICY_ROLLBACK_FILE);
    if fs::symlink_metadata(&legacy_rb).is_ok() {
        return Err("检测到旧版未完成的安全策略回滚日志，已进入严格保护模式".into());
    }
    let staged_path = config_dir.join(MACHINE_POLICY_STAGED_FILE);
    let s_meta = match fs::symlink_metadata(&staged_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("读取未决安全策略事务元数据失败: {e}")),
    };
    if !s_meta.is_file()
        || s_meta.file_type().is_symlink()
        || (s_meta.file_attributes() & 0x0400) != 0
    {
        return Err("未决安全策略事务文件不是普通文件或包含重解析点".into());
    }
    let sealed = fs::read(&staged_path).map_err(|e| format!("读取未决安全策略事务失败: {e}"))?;
    if sealed.is_empty() {
        return Err("未决安全策略事务文件为空或已损坏".into());
    }
    let plain =
        dpapi_unprotect(&sealed).map_err(|e| format!("解密未决安全策略事务失败: {e}"))?;
    let parsed: serde_json::Value =
        serde_json::from_slice(&plain).map_err(|_| "未决安全策略事务格式损坏".to_string())?;
    if parsed.get("version").and_then(|v| v.as_u64()) != Some(1) {
        return Err("不支持的未决安全策略事务版本".into());
    }
    let Some(staged_tx_id) = parsed
        .get("tx_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    else {
        return Err("未决安全策略事务缺少 tx_id".into());
    };
    let staged_map = parse_policy_map_from_value(&parsed)?;
    let PolicyAnchorState::Known { db_root, db_instance_id, tx_id, reconnect } = anchor else {
        return Err("存在未决安全策略事务但无法确认数据库提交锚点，已进入严格保护模式".into());
    };
    let committed_opt = tx_id.as_deref();
    let root_matches = parsed.get("db_root").and_then(|v| v.as_str()) == Some(db_root.as_str());
    // 同路径重建的空库不能回滚原库的事务。旧日志仅允许凭已提交的事务号前滚。
    let same_instance = match parsed.get("db_instance_id") {
        Some(value) => root_matches && value.as_str().is_some_and(|id| {
            !id.is_empty() && db_instance_id.as_deref() == Some(id)
        }),
        None => committed_opt == Some(staged_tx_id)
            && (root_matches || (!reconnect && parsed.get("db_root").is_none())),
    };
    if !same_instance {
        return Err("未决安全策略事务属于其他或已隔离重建的数据库实例，已进入严格保护模式".into());
    }
    if committed_opt == Some(staged_tx_id) {
        // SQLite 已完成原子提交 -> 执行确定性前滚晋升
        let target = config_dir.join(MACHINE_POLICY_FILE);
        let final_cipher = encode_policy_payload(&staged_map)?;
        write_exclusive_temp_and_replace(config_dir, MACHINE_POLICY_FILE, &target, &final_cipher)?;
    }
    fs::remove_file(&staged_path)
        .map_err(|e| format!("清理已裁决的安全策略预写事务文件失败: {e}"))
}

/// DPAPI 权威策略两阶段预写提交守卫（P0-01）：
/// - 准备阶段仅写入 `machine_policy.staged.dpapi`，**绝不提前覆盖正式 `machine_policy.dpapi`**；
/// - 调用方将 `guard.tx_id()` 一并写入 SQLite 事务（作为唯一原子提交点）；
/// - SQLite 提交成功后调用 `guard.commit()` 晋升至正式 `machine_policy.dpapi` 并移除预写日志；即使在 SQLite 提交后立刻断电或日志短暂被占，下次读取也会按匹配的 `__policy_tx_id` 自动前滚而非错误回滚。
pub(crate) struct MachinePolicyGuard {
    config_dir: PathBuf,
    path: PathBuf,
    staged_path: PathBuf,
    db_instance_id: String,
    tx_id: String,
    final_encrypted: Vec<u8>,
    untrusted_sink: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    finished: bool,
}

impl MachinePolicyGuard {
    pub(crate) fn db_instance_id(&self) -> &str {
        &self.db_instance_id
    }

    pub(crate) fn tx_id(&self) -> &str {
        &self.tx_id
    }

    pub(crate) fn commit(&mut self) -> Result<(), String> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        if let Err(e) = write_exclusive_temp_and_replace(
            &self.config_dir,
            MACHINE_POLICY_FILE,
            &self.path,
            &self.final_encrypted,
        ) {
            if let Some(ref sink) = self.untrusted_sink {
                sink.store(true, std::sync::atomic::Ordering::Release);
            }
            return Err(format!("晋升已提交安全策略至正式文件失败: {e}"));
        }
        if let Err(e) = fs::remove_file(&self.staged_path) {
            if let Some(ref sink) = self.untrusted_sink {
                sink.store(true, std::sync::atomic::Ordering::Release);
            }
            return Err(format!("清理已提交安全策略预写日志失败: {e}"));
        }
        Ok(())
    }

    pub(crate) fn rollback(&mut self) -> Result<(), String> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        discard_uncommitted_staged_policy_if_tx_matches(&self.config_dir, &self.tx_id)
            .inspect_err(|_| {
                if let Some(ref sink) = self.untrusted_sink {
                    sink.store(true, std::sync::atomic::Ordering::Release);
                }
            })
    }
}

// 迁移回滚只能撤销自己预写的策略，删除前在独占句柄上复核密文。
pub(crate) fn discard_uncommitted_staged_policy_if_tx_matches(
    config_dir: &Path, expected_tx_id: &str,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let path = config_dir.join(MACHINE_POLICY_STAGED_FILE);
    if crate::backup::is_reparse_or_symlink(config_dir)? || crate::backup::is_reparse_or_symlink(&path)? {
        return Err("安全策略预写日志路径包含重解析点".into());
    }
    let sealed = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let plain = dpapi_unprotect(&sealed)?;
    let value: serde_json::Value = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
    if expected_tx_id.is_empty() || value["version"].as_u64() != Some(1)
        || value["tx_id"].as_str() != Some(expected_tx_id)
    {
        return Err("未决策略事务不匹配，已保留预写日志".into());
    }
    let hash = Sha256::digest(&sealed).into();
    if !crate::backup::remove_verified_file_atomic(&path, sealed.len() as u64, &hash).removed_or_absent() {
        return Err("回滚清理未提交策略预写日志失败".into());
    }
    Ok(())
}

impl Drop for MachinePolicyGuard {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.rollback();
        }
    }
}

/// 读取经 Windows DPAPI 绑定当前登录用户的本机权威机器级策略表（结合 SQLite 原子提交锚点精确前滚已提交事务、回滚未提交事务）
pub(crate) fn load_authoritative_machine_policy_with_anchor(
    config_dir: &Path,
    anchor: &PolicyAnchorState,
) -> Result<MachinePolicyLoad, String> {
    use std::os::windows::fs::MetadataExt;
    if config_dir.exists() {
        let dir_meta = fs::symlink_metadata(config_dir)
            .map_err(|e| format!("读取安全配置目录元数据失败: {e}"))?;
        if dir_meta.file_type().is_symlink() || (dir_meta.file_attributes() & 0x0400) != 0 {
            return Err("安全配置目录包含符号链接或重解析点".into());
        }
        reconcile_staged_machine_policy(config_dir, anchor)?;
    }
    let path = config_dir.join(MACHINE_POLICY_FILE);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(MachinePolicyLoad::NotInitialized);
        }
        Err(e) => return Err(format!("读取本机权威策略元数据失败: {e}")),
    };
    if !meta.is_file() || meta.file_type().is_symlink() || (meta.file_attributes() & 0x0400) != 0 {
        return Err("本机权威策略文件不是普通文件或包含重解析点".into());
    }
    let encrypted = fs::read(&path).map_err(|e| format!("读取本机权威策略文件失败: {e}"))?;
    if encrypted.is_empty() {
        return Err("本机权威策略文件为空或已损坏".into());
    }
    let plain = dpapi_unprotect(&encrypted)?;
    let parsed: serde_json::Value =
        serde_json::from_slice(&plain).map_err(|_| "本机权威策略反序列化失败".to_string())?;
    if parsed.get("version").and_then(|v| v.as_u64()) != Some(1) {
        return Err("不支持的本机权威策略版本".into());
    }
    let map = parse_policy_map_from_value(&parsed)?;
    Ok(MachinePolicyLoad::Loaded(map))
}

/// 预写本机权威机器级策略预备事务 (`machine_policy.staged.dpapi`)，不动正式策略文件，等待 SQLite 唯一提交点成功后调用 `commit()` 晋升
pub(crate) fn save_authoritative_machine_policy_staged(
    config_dir: &Path,
    map: &std::collections::BTreeMap<String, String>,
    anchor: &PolicyAnchorState,
    db_root: &Path,
    db_instance_id: &str,
    untrusted_sink: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<MachinePolicyGuard, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = SECRET_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tx_id = format!("{}-{nanos:016x}-{seq:016x}", std::process::id());
    save_authoritative_machine_policy_staged_with_id(
        config_dir, map, anchor, db_root, db_instance_id, untrusted_sink, tx_id,
    )
}

pub(crate) fn save_authoritative_machine_policy_staged_with_id(
    config_dir: &Path,
    map: &std::collections::BTreeMap<String, String>,
    anchor: &PolicyAnchorState,
    db_root: &Path,
    db_instance_id: &str,
    untrusted_sink: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    tx_id: String,
) -> Result<MachinePolicyGuard, String> {
    use std::os::windows::fs::MetadataExt;
    fs::create_dir_all(config_dir).map_err(|e| format!("创建安全配置目录失败: {e}"))?;
    let dir_meta = fs::symlink_metadata(config_dir).map_err(|e| e.to_string())?;
    if dir_meta.file_type().is_symlink() || (dir_meta.file_attributes() & 0x0400) != 0 {
        return Err("安全配置目录包含符号链接或重解析点".into());
    }
    reconcile_staged_machine_policy(config_dir, anchor).inspect_err(|_| {
        if let Some(sink) = &untrusted_sink {
            sink.store(true, std::sync::atomic::Ordering::Release);
        }
    })?;
    let path = config_dir.join(MACHINE_POLICY_FILE);
    match fs::symlink_metadata(&path) {
        Ok(m) => {
            if !m.is_file() || m.file_type().is_symlink() || (m.file_attributes() & 0x0400) != 0 {
                return Err("本机权威策略文件包含重解析点或非普通文件".into());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("读取权威策略状态失败: {e}")),
    }
    if db_instance_id.len() != 32 || !db_instance_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("数据库实例标识无效，已拒绝预写安全策略".into());
    }
    let staged_payload = Zeroizing::new(
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "tx_id": tx_id,
            "db_root": crate::backup::normalize_local_key(db_root),
            "db_instance_id": db_instance_id,
            "policy": map,
        }))
        .map_err(|e| format!("序列化预写安全策略失败: {e}"))?,
    );
    let staged_encrypted = dpapi_protect(&staged_payload)?;
    let final_encrypted = encode_policy_payload(map)?;
    let staged_path = config_dir.join(MACHINE_POLICY_STAGED_FILE);
    write_exclusive_temp_and_replace(
        config_dir,
        MACHINE_POLICY_STAGED_FILE,
        &staged_path,
        &staged_encrypted,
    )?;
    Ok(MachinePolicyGuard {
        config_dir: config_dir.to_path_buf(),
        path,
        staged_path,
        db_instance_id: db_instance_id.to_owned(),
        tx_id,
        final_encrypted,
        untrusted_sink,
        finished: false,
    })
}

/// 直接原子加密落盘本机权威机器级策略表（用于无并发事务或已知锚点的初始化路径）
pub(crate) fn save_authoritative_machine_policy(
    config_dir: &Path,
    map: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    fs::create_dir_all(config_dir).map_err(|e| format!("创建安全配置目录失败: {e}"))?;
    let dir_meta = fs::symlink_metadata(config_dir).map_err(|e| e.to_string())?;
    if dir_meta.file_type().is_symlink() || (dir_meta.file_attributes() & 0x0400) != 0 {
        return Err("安全配置目录包含符号链接或重解析点".into());
    }
    let path = config_dir.join(MACHINE_POLICY_FILE);
    let final_encrypted = encode_policy_payload(map)?;
    write_exclusive_temp_and_replace(config_dir, MACHINE_POLICY_FILE, &path, &final_encrypted)
}

pub(crate) fn dpapi_seal_local_receipt(plain: &[u8]) -> Result<Vec<u8>, String> {
    dpapi_protect(plain)
}

pub(crate) fn dpapi_open_local_receipt(cipher: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    dpapi_unprotect(cipher)
}

fn ocr_key_path(config_dir: &Path) -> PathBuf {
    config_dir.join(OCR_KEY_FILE)
}

/// 检查本机是否已加密保存 OCR Vision API Key
pub fn has_ocr_api_key(config_dir: &Path) -> bool {
    ocr_key_path(config_dir).is_file()
}

/// 使用 Windows DPAPI（绑定当前登录用户）加密保存 OCR Vision API Key，绝不写入 SQLite 或明文备份。
/// 传入空字符串时删除已保存密钥；拒绝任何控制字符以防 HTTP Header 注入。
pub fn save_ocr_api_key_for_origin(config_dir: &Path, origin: &str, plain: &str) -> Result<(), String> {
    let path = ocr_key_path(config_dir);
    let trimmed = plain.trim();
    if trimmed.is_empty() {
        if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("清除 OCR API Key 失败: {e}"))?;
        }
        return Ok(());
    }
    if origin.is_empty() {
        return Err(ORIGIN_CHANGED.into());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("API Key 包含非法控制字符或换行，请重新复制单行密钥".into());
    }
    let mut payload = Zeroizing::new(Vec::new());
    serde_json::to_writer(&mut *payload, &std::collections::BTreeMap::from([("origin", origin), ("key", trimmed)]))
        .map_err(|_| "序列化凭据失败")?;
    let encrypted = dpapi_protect(&payload)?;
    write_exclusive_temp_and_replace(config_dir, OCR_KEY_FILE, &path, &encrypted)
        .map_err(|e| format!("原子保存 OCR API Key 失败: {e}"))
}

fn atomic_replace_file(src: &Path, dest: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let a: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let b: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        MoveFileExW(
            windows::core::PCWSTR(a.as_ptr()),
            windows::core::PCWSTR(b.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| e.to_string())
}

const ORIGIN_CHANGED: &str = "Vision 接口地址已变更，请重新输入并保存 API Key";

pub fn load_ocr_api_key_for_origin(config_dir: &Path, expected_origin: &str) -> Result<Zeroizing<String>, String> {
    read_key(config_dir, expected_origin, false)
}

/// 仅在启动时用本机已有配置绑定一次旧凭据。网络请求禁止按请求地址认领旧密钥。
pub fn bind_legacy_key(config_dir: &Path, origin: &str) -> Result<(), String> {
    read_key(config_dir, origin, true).map(drop)
}

fn read_key(config_dir: &Path, expected_origin: &str, allow_legacy: bool) -> Result<Zeroizing<String>, String> {
    let path = ocr_key_path(config_dir);
    if !path.is_file() {
        return Ok(Zeroizing::new(String::new()));
    }
    let encrypted = fs::read(&path).map_err(|e| format!("读取加密 OCR API Key 失败: {e}"))?;
    if encrypted.is_empty() {
        return Ok(Zeroizing::new(String::new()));
    }
    let decrypted = dpapi_unprotect(&encrypted)?;
    let text = std::str::from_utf8(decrypted.as_slice())
        .map_err(|_| "已保存的 OCR API Key 内容无效，请重新输入".to_string())?;
    let key = if text.starts_with('{') {
        let mut data: serde_json::Value = serde_json::from_str(text).map_err(|_| ORIGIN_CHANGED)?;
        let Some(serde_json::Value::String(key)) = data.get_mut("key").map(serde_json::Value::take) else {
            return Err(ORIGIN_CHANGED.into());
        };
        let key = Zeroizing::new(key);
        if expected_origin.is_empty() || data["origin"].as_str() != Some(expected_origin) {
            return Err(ORIGIN_CHANGED.into());
        }
        key
    } else if allow_legacy {
        save_ocr_api_key_for_origin(config_dir, expected_origin, text)?;
        Zeroizing::new(text.to_owned())
    } else {
        return Err(ORIGIN_CHANGED.into());
    };
    if key.chars().any(|c| c.is_control()) {
        return Err("已保存的 OCR API Key 含非法控制字符，请清除后重新保存".into());
    }
    Ok(key)
}

fn dpapi_protect(plain: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let mut input_buf = Zeroizing::new(plain.to_vec());
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input_buf.len()).map_err(|_| "API Key 过长")?,
        pbData: input_buf.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &in_blob,
            windows::core::w!("LitePaste OCR Vision API Key"),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("DPAPI 加密失败: {e}"))?;
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(out_blob.pbData.cast()));
        Ok(slice)
    }
}

fn dpapi_unprotect(cipher: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let mut input_buf = cipher.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input_buf.len()).map_err(|_| "加密数据过长")?,
        pbData: input_buf.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("DPAPI 解密失败: {e}"))?;
        let data = Zeroizing::new(
            std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec(),
        );
        std::ptr::write_bytes(out_blob.pbData, 0, out_blob.cbData as usize);
        let _ = LocalFree(HLOCAL(out_blob.pbData.cast()));
        Ok(data)
    }
}

pub fn contains_secret_in_payload(text: &str, html: Option<&[u8]>, rtf: Option<&[u8]>) -> bool {
    contains_secret(text) || [html, rtf].into_iter().flatten()
        .any(|bytes| !bytes.is_empty() && contains_secret(&String::from_utf8_lossy(bytes)))
}

/// 高置信凭据扫描：只检查 ASCII token，原文不复制、不写日志。
pub fn contains_secret(text: &str) -> bool {
    if text.lines().any(|line| line.find("-----BEGIN ").is_some_and(|p| line[p+11..].contains("PRIVATE KEY-----"))) { return true; }
    let b=text.as_bytes();
    let word=|c:u8| c.is_ascii_alphanumeric() || c==b'_';
    let token=|c:u8| word(c) || c==b'-';
    for i in 0..b.len() {
        if i>0 && token(b[i-1]) { continue; }
        let tail=&b[i..];
        for (prefix,min) in [("ghp_",36),("gho_",36),("ghu_",36),("ghs_",36),("ghr_",36),("github_pat_",40),("sk-proj-",32),("sk-",32),("xoxb-",20),("xoxa-",20),("xoxp-",20),("xoxr-",20),("xoxs-",20)] {
            if tail.starts_with(prefix.as_bytes()) {
                let rest=&tail[prefix.len()..];
                let n=rest.iter().take_while(|&&c| if prefix.starts_with("gh") { word(c) } else { token(c) }).count();
                if n>=min && rest.get(n).is_none_or(|&c|!token(c)) { return true; }
            }
        }
        for prefix in ["api","access","refresh","secret"] {
            if tail.len()<prefix.len() || !tail[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes()) { continue; }
            let mut rest=&tail[prefix.len()..];
            if rest.first().is_some_and(|c|matches!(c,b'_'|b'-')) { rest=&rest[1..]; }
            if rest.len()>=6 && rest[..6].eq_ignore_ascii_case(b"token_") && rest[6..].iter().take_while(|&&c|token(c)).count()>=24 { return true; }
        }
        if tail.starts_with(b"AKIA") || tail.starts_with(b"ASIA") {
            let n=tail[4..].iter().take_while(|&&c|c.is_ascii_uppercase() || c.is_ascii_digit()).count();
            if n==16 && tail.get(20).is_none_or(|&c|!token(c)) { return true; }
        }
        if tail.starts_with(b"eyJ") {
            let n=tail.iter().take_while(|&&c|token(c)||c==b'.').count();
            let mut parts=tail[..n].split(|&c|c==b'.');
            if (0..3).all(|_|parts.next().is_some_and(|p|p.len()>=8)) && parts.next().is_none() { return true; }
        }
        if tail.get(..6).is_some_and(|v| v.eq_ignore_ascii_case(b"bearer"))
            && matches!(tail.get(6), Some(b' ' | b'\t'))
        {
            let n = tail[7..].trim_ascii_start().iter().take_while(|&&c| token(c) || b".~+/=".contains(&c)).count();
            let header = b[..i].trim_ascii_end();
            if n >= 24 || (n > 0 && header.len() >= 14 && header[header.len()-14..].eq_ignore_ascii_case(b"authorization:")) {
                return true;
            }
        }
        for key in ["api_key","secret_key","client_secret","access_token","refresh_token","auth_token","bearer"] {
            if tail.len()<key.len() || !tail[..key.len()].iter().zip(key.bytes()).all(|(&a,c)|a.to_ascii_lowercase()==c || (c==b'_' && a==b'-')) { continue; }
            let mut rest=&tail[key.len()..];
            if rest.first().is_some_and(|&c|token(c)) { continue; }
            if rest.first().is_some_and(|c|matches!(c,b'\''|b'"')) { rest=&rest[1..]; }
            rest=rest.trim_ascii_start();
            if !rest.first().is_some_and(|c|matches!(c,b':'|b'=')) { continue; }
            rest=rest[1..].trim_ascii_start();
            if rest.first().is_some_and(|c|matches!(c,b'\''|b'"')) { rest=&rest[1..]; }
            if rest.iter().take_while(|&&c|token(c)||b".~+/=".contains(&c)).count()>=24 { return true; }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_and_boundaries() {
        for (prefix,min) in [("ghp_",36),("gho_",36),("ghu_",36),("ghs_",36),("ghr_",36),("github_pat_",40),("sk-proj-",32),("sk-",32),("xoxb-",20),("xoxa-",20),("xoxp-",20),("xoxr-",20),("xoxs-",20)] {
            assert!(contains_secret(&format!("\"{prefix}{}\"","a".repeat(min))));
            // sk-proj- 的短一位样本仍满足通用 sk- 规则，两条规则取并集。
            if prefix != "sk-proj-" { assert!(!contains_secret(&format!("{prefix}{}","a".repeat(min-1))),"{prefix}"); }
        }
        for prefix in ["API_token_","Access-token_","refreshtoken_","SECRET_TOKEN_"] { assert!(contains_secret(&format!("{prefix}{}","a".repeat(24)))); }
        for key in ["API_KEY","secret-key","client_secret","access-token","refresh_token","AUTH_TOKEN","bearer"] { assert!(contains_secret(&format!("\"{key}\": \"{}\"","a".repeat(24)))); }
        for s in [format!("ghp_{}","a".repeat(36)),format!("github_pat_{}","b".repeat(40)),format!("sk-proj-{}","A-".repeat(16)),format!("xoxb-{}","1".repeat(20)),format!("Access_Token_{}","z".repeat(24)),"-----BEGIN OPENSSH PRIVATE KEY-----".into(),"AKIA1234567890ABCDEF".into(),"eyJabcde.abcdefgh.abcdefgh".into(),format!("{{\"client-secret\": \"{}\"}}","a".repeat(24)),format!("API_KEY='{}'","x".repeat(24))] { assert!(contains_secret(&s),"{s}"); }
        for s in ["普通文本", "验证码 123456", "api_key=short", "xAKIA1234567890ABCDEF", "AKIA1234567890ABCDEFG", "eyJabcde.abcdefgh.short", "-----BEGIN PUBLIC KEY-----"] { assert!(!contains_secret(s),"{s}"); }
        assert!(!contains_secret(&format!("prefixghp_{}","a".repeat(36))));
    }

    #[test]
    fn dpapi_ocr_api_key_roundtrip_and_clear() {
        let dir = std::env::temp_dir().join(format!("litepaste-dpapi-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(!has_ocr_api_key(&dir));
        assert!(load_ocr_api_key_for_origin(&dir, "https://a:443").unwrap().is_empty());

        save_ocr_api_key_for_origin(&dir, "https://a:443", "  sk-test-secret-key-1234567890  ").unwrap();
        assert!(has_ocr_api_key(&dir));
        let raw_on_disk = fs::read(ocr_key_path(&dir)).unwrap();
        assert!(!raw_on_disk.windows(7).any(|w| w == b"sk-test"));
        assert_eq!(load_ocr_api_key_for_origin(&dir, "https://a:443").unwrap().as_str(), "sk-test-secret-key-1234567890");

        save_ocr_api_key_for_origin(&dir, "https://a:443", "   ").unwrap();
        assert!(!has_ocr_api_key(&dir));
        assert!(load_ocr_api_key_for_origin(&dir, "https://a:443").unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_key_requires_explicit_binding_then_rejects_other_origins() {
        let dir = crate::storage::tests::fixture().data_dir();
        fs::write(ocr_key_path(&dir), dpapi_protect(b"legacy").unwrap()).unwrap();
        let origin = "https://a:443";
        assert!(load_ocr_api_key_for_origin(&dir, origin).is_err());
        bind_legacy_key(&dir, origin).unwrap();
        assert_eq!(load_ocr_api_key_for_origin(&dir, origin).unwrap().as_str(), "legacy");
        for other in ["https://a:444", "http://a:443", "https://b:443", ""] {
            assert_eq!(load_ocr_api_key_for_origin(&dir, other).unwrap_err(), ORIGIN_CHANGED);
            assert!(bind_legacy_key(&dir, other).is_err());
        }
    }

    #[test]
    fn rich_and_bearer_secrets() {
        assert!(contains_secret("Authorization: Bearer short"));
        assert!(!contains_secret("Bearer short"));
        let bytes = b"\xff bEaReR 123456789012345678901234";
        assert!(contains_secret_in_payload("ok", Some(bytes), None));
        assert!(contains_secret_in_payload("ok", None, Some(bytes)));
        assert!(!contains_secret_in_payload("ok", Some(b""), None));
    }
}
