use std::fs::{self,File};
use std::io::{Read,Write,BufReader,BufWriter};
use std::path::{Path,PathBuf};
use std::sync::{Mutex,atomic::{AtomicU64,Ordering}};
use argon2::{Algorithm,Argon2,Params,Version};
use chacha20poly1305::{XChaCha20Poly1305,XNonce,KeyInit,aead::AeadInPlace};
use zeroize::Zeroizing;
use rusqlite::{Connection,OptionalExtension,params};
use sha2::{Digest,Sha256};
use crate::storage::Storage;

pub static HEAVY_LOCK: Mutex<()> = Mutex::new(());
const MAGIC: &[u8;12]=b"LPBACKUP0001";
const FRAME: usize=65536;
const INTEGRITY: &str="备份密码错误或文件已损坏";
static NEXT: AtomicU64=AtomicU64::new(0);
fn error(e:impl std::fmt::Display)->String {e.to_string()}
struct TempDir(PathBuf);
impl TempDir {
    fn new(parent:&Path)->Result<Self,String> {
        fs::create_dir_all(parent).map_err(error)?;
        loop {let p=parent.join(format!(".litepaste-stage-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));match fs::create_dir(&p) {Ok(())=>return Ok(Self(p)),Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>continue,Err(e)=>return Err(error(e))}}
    }
}
impl Drop for TempDir {fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
fn random<const N:usize>() -> Result<[u8;N],String> {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom,BCRYPT_ALG_HANDLE,BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let mut b=[0;N];unsafe {BCryptGenRandom(BCRYPT_ALG_HANDLE::default(),&mut b,BCRYPT_USE_SYSTEM_PREFERRED_RNG)}.ok().map_err(error)?;Ok(b)
}
fn hex(b:&[u8])->String {b.iter().map(|v|format!("{v:02x}")).collect()}
fn unhex<const N:usize>(s:&str)->Result<[u8;N],String> {if s.len()!=N*2||!s.is_ascii(){return Err(INTEGRITY.into());}let mut b=[0;N];for (i,v) in b.iter_mut().enumerate(){*v=u8::from_str_radix(&s[i*2..i*2+2],16).map_err(|_|INTEGRITY)?;}Ok(b)}
fn derive(password:&str,salt:&[u8])->Result<Zeroizing<[u8;32]>,String> {
    let _heavy=HEAVY_LOCK.lock().map_err(error)?;
    let mut key=Zeroizing::new([0;32]);
    let kdf=Argon2::new(Algorithm::Argon2id,Version::V0x13,Params::new(19456,2,1,Some(32)).map_err(error)?);
    kdf.hash_password_into(password.as_bytes(),salt,key.as_mut()).map_err(error)?;
    Ok(key)
}
fn nonce(prefix:&[u8;16],index:u64)->[u8;24] {let mut n=[0;24];n[..16].copy_from_slice(prefix);n[16..].copy_from_slice(&index.to_le_bytes());n}
fn aad(index:u64,final_frame:bool)->[u8;9] {let mut a=[0;9];a[..8].copy_from_slice(&index.to_le_bytes());a[8]=final_frame as u8;a}
fn encrypt(src:&Path,dest:&Path,password:&str)->Result<(),String> {
    let salt=random::<16>()?;let prefix=random::<16>()?;let key=derive(password,&salt)?;
    let cipher=XChaCha20Poly1305::new_from_slice(key.as_ref()).map_err(error)?;
    let header=serde_json::json!({"kdf":{"memory_kib":19456,"time_cost":2,"parallelism":1,"salt_hex":hex(&salt)},"base_nonce_hex":hex(&prefix)}).to_string();
    let mut input=BufReader::new(File::open(src).map_err(error)?);let mut out=BufWriter::new(File::create(dest).map_err(error)?);
    out.write_all(MAGIC).map_err(error)?;out.write_all(&(header.len() as u32).to_le_bytes()).map_err(error)?;out.write_all(header.as_bytes()).map_err(error)?;
    let mut buffer=Zeroizing::new(Vec::with_capacity(FRAME+16));let mut index=0;
    loop {
        buffer.resize(FRAME,0);let mut n=0;
        while n<FRAME {let read=input.read(&mut buffer[n..]).map_err(error)?;if read==0 {break;}n+=read;}
        buffer.truncate(n);let final_frame=n==0;
        cipher.encrypt_in_place(XNonce::from_slice(&nonce(&prefix,index)),&aad(index,final_frame),&mut *buffer).map_err(|_|INTEGRITY)?;
        out.write_all(&(buffer.len() as u32).to_le_bytes()).map_err(error)?;out.write_all(&buffer).map_err(error)?;
        if final_frame {break;}index=index.checked_add(1).ok_or(INTEGRITY)?;
    }
    out.flush().map_err(error)
}
fn decrypt(src:&Path,dest:&Path,password:&str)->Result<(),String> {
    let mut input=BufReader::new(File::open(src).map_err(error)?);let mut magic=[0;12];input.read_exact(&mut magic).map_err(|_|INTEGRITY)?;
    if &magic!=MAGIC {return Err(INTEGRITY.into());}
    let mut len=[0;4];input.read_exact(&mut len).map_err(|_|INTEGRITY)?;let n=u32::from_le_bytes(len) as usize;
    if n>4096 {return Err(INTEGRITY.into());}let mut header=vec![0;n];input.read_exact(&mut header).map_err(|_|INTEGRITY)?;
    let h:serde_json::Value=serde_json::from_slice(&header).map_err(|_|INTEGRITY)?;
    if h["kdf"]["memory_kib"]!=19456||h["kdf"]["time_cost"]!=2||h["kdf"]["parallelism"]!=1 {return Err(INTEGRITY.into());}
    let salt=unhex::<16>(h["kdf"]["salt_hex"].as_str().ok_or(INTEGRITY)?)?;let prefix=unhex::<16>(h["base_nonce_hex"].as_str().ok_or(INTEGRITY)?)?;
    let key=derive(password,&salt)?;let cipher=XChaCha20Poly1305::new_from_slice(key.as_ref()).map_err(error)?;
    let mut out=BufWriter::new(File::create(dest).map_err(error)?);let mut buffer=Zeroizing::new(Vec::with_capacity(FRAME+16));let mut index=0;
    loop {
        input.read_exact(&mut len).map_err(|_|INTEGRITY)?;let n=u32::from_le_bytes(len) as usize;
        if !(16..=FRAME+16).contains(&n) {return Err(INTEGRITY.into());}let final_frame=n==16;
        buffer.resize(n,0);input.read_exact(&mut buffer).map_err(|_|INTEGRITY)?;
        cipher.decrypt_in_place(XNonce::from_slice(&nonce(&prefix,index)),&aad(index,final_frame),&mut *buffer).map_err(|_|INTEGRITY)?;
        out.write_all(&buffer).map_err(error)?;
        if final_frame {let mut trailing=[0];if input.read(&mut trailing).map_err(error)?!=0 {return Err(INTEGRITY.into());}break;}
        index=index.checked_add(1).ok_or(INTEGRITY)?;
    }
    out.flush().map_err(error)
}
fn copy_tree(src:&Path,dest:&Path)->Result<(),String> {
    fs::create_dir_all(dest).map_err(error)?;if !src.exists(){return Ok(());}
    for entry in fs::read_dir(src).map_err(error)? {let entry=entry.map_err(error)?;let t=entry.file_type().map_err(error)?;if !t.is_file(){return Err("数据目录中含非普通文件".into());}let target=dest.join(entry.file_name());if !target.exists(){fs::copy(entry.path(),target).map_err(error)?;}}
    Ok(())
}
fn snapshot(storage:&Storage,path:&Path)->Result<(),String> {storage.conn.lock().map_err(error)?.execute("VACUUM INTO ?1",[path.to_string_lossy().as_ref()]).map_err(error)?;Ok(())}
// 导出格式只使用单层资源目录。拒绝 Windows 路径别名、设备名和 NTFS 数据流。
fn resource_path(path: &str, folder: &str) -> bool {
    let Some((dir, file)) = path.split_once('/') else { return false; };
    if dir != folder || file.is_empty() || file.ends_with(['.', ' '])
        || file.contains(['/', '\\', ':', '\0']) { return false; }
    let stem = file.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem[3..].chars().count() == 1 && stem.ends_with(['0','1','2','3','4','5','6','7','8','9','¹','²','³']))
}

fn remap_paths(conn:&Connection, root:&Path, unpacked:&Path)->Result<(),String> {
    let tx = conn.unchecked_transaction().map_err(error)?;
    for column in ["image_path","thumb_path","source_exe"] {
        let mut stmt=tx.prepare(&format!("SELECT id,{column} FROM clips WHERE {column}!=''")).map_err(error)?;
        let mut rows=stmt.query([]).map_err(error)?;
        while let Some(row)=rows.next().map_err(error)? {
            let id:i64=row.get(0).map_err(error)?;
            let p:String=row.get(1).map_err(error)?;
            let folder = if column == "source_exe" { "app_icons" } else { "images" };
            let mapped = if resource_path(&p, folder) && unpacked.join(&p).is_file() {
                root.join(&p).to_string_lossy().into_owned()
            } else { String::new() };
            tx.execute(&format!("UPDATE clips SET {column}=?1 WHERE id=?2"),params![mapped,id]).map_err(error)?;
        }
    }
    tx.execute("UPDATE clips SET content=image_path WHERE kind='image'",[]).map_err(error)?;
    // 无条件将导入归档中所有 kind='files' 置为 hash_ver=1，防止外部构造 hash_ver=2 绕过 Phase A 或触发后台外部缩略图读取
    tx.execute("UPDATE clips SET hash_ver=1 WHERE kind='files'",[]).map_err(error)?;
    tx.commit().map_err(error)
}
fn replace_file(src:&Path,dest:&Path)->Result<(),String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MoveFileExW,MOVEFILE_REPLACE_EXISTING,MOVEFILE_WRITE_THROUGH};
    let a:Vec<u16>=src.as_os_str().encode_wide().chain(Some(0)).collect();let b:Vec<u16>=dest.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {MoveFileExW(windows::core::PCWSTR(a.as_ptr()),windows::core::PCWSTR(b.as_ptr()),MOVEFILE_REPLACE_EXISTING|MOVEFILE_WRITE_THROUGH)}.map_err(error)
}
pub fn export(storage:&Storage,dest:&Path,password:Zeroizing<String>)->Result<(),String> {
    let _files=storage.file_gate.lock().map_err(error)?;
    retry_cleanup(&storage.data_dir());
    if dest.parent().and_then(|p|p.canonicalize().ok()).is_some_and(|p|p.starts_with(storage.data_dir().canonicalize().unwrap_or_default())) {return Err("请将备份保存到数据目录之外".into());}
    let temp=TempDir::new(dest.parent().ok_or("备份目标目录无效")?)?;let db=temp.0.join("snapshot.db");snapshot(storage,&db)?;
    let conn=Connection::open(&db).map_err(error)?;
    // 导出快照绝不打包或外泄待物理擦除的敏感截图墓碑（deleted_at = 1），保留普通可撤销缓冲（deleted_at > 1）
    conn.execute("DELETE FROM clips WHERE deleted_at = 1", []).map_err(error)?;
    let zip_path=temp.0.join("plain.zip");let mut zip=zip::ZipWriter::new(BufWriter::new(File::create(&zip_path).map_err(error)?));
    let options=zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut written=std::collections::HashSet::new();
    let mut entries = 0usize;
    let mut remaining = MAX_TOTAL;
    for column in ["image_path","thumb_path","source_exe"] {
        let mut stmt=conn.prepare(&format!("SELECT id,{column} FROM clips WHERE {column}!=''")).map_err(error)?;let mut rows=stmt.query([]).map_err(error)?;
        while let Some(row)=rows.next().map_err(error)? {
            let id:i64=row.get(0).map_err(error)?;let p:String=row.get(1).map_err(error)?;let mut path=PathBuf::from(&p);let icon=column=="source_exe";
            let native_exe=icon && !path.extension().is_some_and(|e|e.eq_ignore_ascii_case("png"));
            if native_exe {path=storage.data_dir().join("app_icons").join(format!("app_{}.png",&hex(&Sha256::digest(p.to_lowercase().as_bytes()))[..24]));}
            if !path.is_file(){continue;}
            let folder=if icon {"app_icons"}else{"images"};
            let name=if native_exe || path.parent()==Some(storage.data_dir().join(folder).as_path()) {format!("{folder}/{}",path.file_name().unwrap().to_string_lossy())} else {format!("{}/{}.{}",if icon {"app_icons"}else{"images"},hex(&Sha256::digest(p.as_bytes())),path.extension().and_then(|s|s.to_str()).unwrap_or("bin"))};
            if written.insert(name.clone()) {
                entries += 1;
                check_archive_size(entries, None)?;
                zip.start_file(&name,options).map_err(error)?;
                copy_entry(&mut File::open(&path).map_err(error)?,&mut zip,&mut remaining)?;
            }
            conn.execute(&format!("UPDATE clips SET {column}=?1 WHERE id=?2"),params![name,id]).map_err(error)?;
        }
    }
    conn.execute("UPDATE clips SET content=image_path WHERE kind='image'",[]).map_err(error)?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE; VACUUM;").map_err(error)?;drop(conn);
    let manifest_bytes = br#"{"format":1,"application":"LitePaste"}"#;
    entries += 2;
    check_archive_size(entries, None)?;
    zip.start_file("manifest.json",options).map_err(error)?;
    copy_entry(&mut &manifest_bytes[..],&mut zip,&mut remaining)?;
    zip.start_file("db/litepaste.db",options).map_err(error)?;
    copy_entry(&mut File::open(db).map_err(error)?,&mut zip,&mut remaining)?;
    zip.finish().map_err(error)?.flush().map_err(error)?;
    let complete=temp.0.join("complete.lpbackup");if password.is_empty(){fs::rename(&zip_path,&complete).map_err(error)?;}else{encrypt(&zip_path,&complete,&password)?;}
    // 只在全部写入成功后替换用户选择的备份文件。
    replace_file(&complete,dest)
}
const MAX_ENTRY: u64 = 256 * 1024 * 1024;
const MAX_TOTAL: u64 = 2 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 50_000;
const TOO_LARGE: &str = "备份条目数或解压大小超限";

fn check_archive_size(entries: usize, declared_size: Option<u128>) -> Result<(), String> {
    if entries > MAX_ENTRIES || declared_size.is_some_and(|n| n > MAX_TOTAL as u128) {
        return Err(TOO_LARGE.into());
    }
    Ok(())
}

fn copy_entry(input: &mut impl Read, output: &mut impl Write, remaining: &mut u64) -> Result<(), String> {
    let limit = MAX_ENTRY.min(*remaining);
    let written = std::io::copy(&mut input.take(limit + 1), output).map_err(error)?;
    if written > limit { return Err(TOO_LARGE.into()); }
    *remaining -= written;
    Ok(())
}

fn unpack(src:&Path,password:&str,temp:&Path)->Result<PathBuf,String> {
    let mut prefix=[0;4];File::open(src).map_err(error)?.read_exact(&mut prefix).map_err(|_|INTEGRITY)?;
    let decrypted=temp.join("decrypted.zip");let zip_path=if &prefix==b"PK\x03\x04" {src} else {decrypt(src,&decrypted,password)?;&decrypted};
    let mut zip=zip::ZipArchive::new(BufReader::new(File::open(zip_path).map_err(error)?)).map_err(|_|INTEGRITY)?;
    check_archive_size(zip.len(), zip.decompressed_size())?;
    let mut remaining = MAX_TOTAL;
    let root=temp.join("unpacked");fs::create_dir(&root).map_err(error)?;
    for i in 0..zip.len() {
        let mut entry=zip.by_index(i).map_err(|_|INTEGRITY)?;
        if entry.size() > MAX_ENTRY.min(remaining) { return Err(TOO_LARGE.into()); }
        if entry.enclosed_name().is_none() || entry.unix_mode().is_some_and(|m|m&0o170000==0o120000) {
            return Err("备份包含不安全路径".into());
        }
        if entry.is_dir() { continue; }
        let name=entry.name();
        if !matches!(name, "manifest.json" | "db/litepaste.db")
            && !resource_path(name, "images") && !resource_path(name, "app_icons") {
            return Err("备份包含未知文件".into());
        }
        let dest=root.join(name);
        fs::create_dir_all(dest.parent().unwrap()).map_err(error)?;
        let mut file=fs::OpenOptions::new().write(true).create_new(true).open(dest).map_err(error)?;
        copy_entry(&mut entry,&mut file,&mut remaining)?;
    }
    let manifest:serde_json::Value=serde_json::from_reader(File::open(root.join("manifest.json")).map_err(error)?.take(8192)).map_err(error)?;
    if manifest["format"]!=1||manifest["application"]!="LitePaste" {return Err("不支持的备份格式".into());}
    let conn=Connection::open_with_flags(root.join("db/litepaste.db"),rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(error)?;
    let check:String=conn.query_row("PRAGMA quick_check",[],|r|r.get(0)).map_err(error)?;if check!="ok"{return Err(INTEGRITY.into());}drop(conn);
    fs::rename(root.join("db/litepaste.db"),root.join("litepaste.db")).map_err(error)?;
    // 在临时目录完成旧版本迁移，不改动当前数据库。
    let db = root.join("litepaste.db");
    let schema = Connection::open(&db).map_err(error)?;
    // 不执行归档提供的触发器。由本机重新安装 FTS 和富文本清理触发器。
    schema.execute_batch("DROP TRIGGER IF EXISTS clips_ai; DROP TRIGGER IF EXISTS clips_ad;
        DROP TRIGGER IF EXISTS clips_au; DROP TRIGGER IF EXISTS clips_payload_delete;").map_err(error)?;
    let safe: bool = schema.query_row("SELECT
        NOT EXISTS(SELECT 1 FROM sqlite_master WHERE type IN ('trigger','view'))
        AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='clips')",
        [], |r|r.get(0)).map_err(error)?;
    if !safe { return Err(INTEGRITY.into()); }
    drop(schema);
    drop(Storage::open_connection(&db).map_err(error)?);
    Ok(root)
}
#[derive(Clone,Copy)] pub enum RestoreMode { Merge, Overwrite }
pub fn restore(storage:&Storage,src:&Path,password:Zeroizing<String>,mode:RestoreMode)->Result<(),String> {
    let temp=TempDir::new(&std::env::temp_dir())?;let unpacked=unpack(src,&password,&temp.0)?;
    let _files=storage.file_gate.lock().map_err(error)?;
    let root=storage.data_dir();let staged=Connection::open(unpacked.join("litepaste.db")).map_err(error)?;remap_paths(&staged,&root,&unpacked)?;drop(staged);
    match mode {RestoreMode::Merge=>merge(storage,&unpacked),RestoreMode::Overwrite=>overwrite(storage,&unpacked)}?;
    storage.conn.lock().map_err(error)?.execute("UPDATE clips SET hash_ver=0 WHERE kind='image' AND hash_ver=1",[]).map_err(error)?;
    drop(_files);let _=storage.run_phase_a_fast_clean();storage.wake_phase_b();Ok(())
}
fn merge(storage:&Storage,unpacked:&Path)->Result<(),String> {
    let conn=storage.conn.lock().map_err(error)?;
    conn.execute("ATTACH DATABASE ?1 AS imported",[unpacked.join("litepaste.db").to_string_lossy().as_ref()]).map_err(error)?;
    let result=(|| {
        let tx=conn.unchecked_transaction().map_err(error)?;
        tx.execute_batch("INSERT INTO groups(name,sort_order,created_at) SELECT name,sort_order,created_at FROM imported.groups WHERE true ON CONFLICT(name) DO NOTHING;
            INSERT INTO clips(kind,content,preview,ocr_text,note,sub_kind,source_exe,deleted_at,hash,image_path,thumb_path,width,height,char_count,source_app,pinned,created_at,updated_at,top_pinned,group_id,use_count,rich_flags,is_sensitive,hash_ver)
            SELECT c.kind,c.content,c.preview,c.ocr_text,c.note,c.sub_kind,c.source_exe,c.deleted_at,c.hash,c.image_path,c.thumb_path,c.width,c.height,c.char_count,c.source_app,c.pinned,c.created_at,c.updated_at,c.top_pinned,COALESCE(g.id,0),c.use_count,c.rich_flags,c.is_sensitive,c.hash_ver
            FROM imported.clips c LEFT JOIN imported.groups ig ON ig.id=c.group_id LEFT JOIN groups g ON g.name=ig.name WHERE true
            ON CONFLICT(hash) DO UPDATE SET pinned=MAX(clips.pinned,excluded.pinned),top_pinned=MAX(clips.top_pinned,excluded.top_pinned),use_count=MAX(clips.use_count,excluded.use_count),
            note=CASE WHEN trim(clips.note)='' OR (trim(excluded.note)!='' AND excluded.updated_at>clips.updated_at)
                THEN excluded.note ELSE clips.note END,
            ocr_text=CASE WHEN trim(clips.ocr_text)='' AND trim(excluded.ocr_text)!='' THEN excluded.ocr_text ELSE clips.ocr_text END,
            rich_flags=clips.rich_flags|excluded.rich_flags,is_sensitive=MAX(clips.is_sensitive,excluded.is_sensitive),
            group_id=CASE WHEN clips.group_id=0 THEN excluded.group_id ELSE clips.group_id END,deleted_at=MIN(clips.deleted_at,excluded.deleted_at),updated_at=MAX(clips.updated_at,excluded.updated_at);
            INSERT INTO clip_payloads(clip_id,html_blob,rtf_blob) SELECT c.id,p.html_blob,p.rtf_blob FROM imported.clip_payloads p JOIN imported.clips old ON old.id=p.clip_id JOIN clips c ON c.hash=old.hash WHERE true
            ON CONFLICT(clip_id) DO UPDATE SET html_blob=CASE WHEN length(excluded.html_blob)>0 THEN excluded.html_blob ELSE html_blob END,rtf_blob=CASE WHEN length(excluded.rtf_blob)>0 THEN excluded.rtf_blob ELSE rtf_blob END;").map_err(error)?;
        for dir in ["images","app_icons"] {copy_tree(&unpacked.join(dir),&storage.data_dir().join(dir))?;}
        tx.commit().map_err(error)
    })();
    let detached=conn.execute_batch("DETACH DATABASE imported").map_err(error);result.and(detached)
}
const MACHINE_KEYS: &[&str] = &[
    "ocr_backend", "ocr_vision_url", "ocr_vision_model", "ocr_vision_auto", "ocr_rapidocr_exe",
    "ocr_model_dir", "run_as_admin", "wake_hotkey", "settings_hotkey",
    "secret_policy", "excluded_apps", "enable_ocr", "auto_check_update",
];

fn retain_local_settings(local: &Connection, staged: &Path) -> Result<(), String> {
    let mut next = Storage::open_connection(staged).map_err(error)?;
    let tx = next.transaction().map_err(error)?;
    // 使用本机定义的键类型及唯一约束，避免外部表的排序规则或生成列改变敏感键语义。
    tx.execute_batch("CREATE TABLE local_settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO local_settings SELECT key,value FROM settings;
        DROP TABLE settings; ALTER TABLE local_settings RENAME TO settings;").map_err(error)?;
    for key in MACHINE_KEYS {
        let value: Option<String> = local.query_row("SELECT value FROM settings WHERE key=?1", [key],
            |r| r.get(0)).optional().map_err(error)?;
        tx.execute("DELETE FROM settings WHERE key=?1", [key]).map_err(error)?;
        if let Some(value) = value {
            tx.execute("INSERT INTO settings(key,value) VALUES(?1,?2)", params![key, value]).map_err(error)?;
        }
    }
    tx.commit().map_err(error)
}

// 只回收本机已确认切换成功的目录，保留来源不明的 .bak_prev。
const CLEANUP_PENDING: &str = ".litepaste-cleanup-pending";
pub(crate) fn retry_cleanup(root: &Path) {
    let marker = root.join(CLEANUP_PENDING);
    if !marker.is_file() || !root.join("litepaste.db").is_file() { return; }
    let previous = crate::storage::previous_dir(root);
    if previous.exists() && fs::remove_dir_all(previous).is_err() {
        crate::diagnostics::event("backup", "cleanup", "busy", 0);
    } else {
        let _ = fs::remove_file(marker);
    }
}

fn overwrite(storage:&Storage,unpacked:&Path)->Result<(),String> {
    let root=storage.data_dir();let parent=root.parent().ok_or("数据目录无父目录")?;let stage=TempDir::new(parent)?;
    fs::copy(unpacked.join("litepaste.db"),stage.0.join("litepaste.db")).map_err(error)?;
    for dir in ["images","app_icons"]{copy_tree(&unpacked.join(dir),&stage.0.join(dir))?;}
    let previous = crate::storage::previous_dir(&root);
    retry_cleanup(&root);
    if previous.exists(){return Err("已有 .bak_prev 回滚目录，请先检查它".into());}
    let mut conn=storage.conn.lock().map_err(error)?;
    retain_local_settings(&conn, &stage.0.join("litepaste.db"))?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").map_err(error)?;
    let empty=Connection::open_in_memory().map_err(error)?;
    drop(std::mem::replace(&mut *conn,empty));
    let result = (|| {
        fs::rename(&root,&previous).map_err(error)?;
        fs::rename(&stage.0,&root).map_err(error)?;
        Storage::open_connection(&root.join("litepaste.db")).map_err(error)
    })();
    match result {
        Ok(next) => {
            *conn = next;
            storage.generation.fetch_add(1,Ordering::AcqRel);
        }
        Err(reason) => {
            if previous.exists() {
                if root.exists() { fs::rename(&root, &stage.0).map_err(error)?; }
                fs::rename(&previous,&root).map_err(error)?;
            }
            *conn = Storage::open_connection(&root.join("litepaste.db")).map_err(error)?;
            return Err(reason);
        }
    }
    if fs::write(root.join(CLEANUP_PENDING), []).is_ok() {
        retry_cleanup(&root);
    } else {
        crate::diagnostics::event("backup", "cleanup", "busy", 0);
    }
    Ok(())
}
pub fn relocate_data_dir(storage:&Storage,target:&Path)->Result<(),String> {relocate_at(storage,target,&Storage::bootstrap_dir()?)}
fn relocate_at(storage:&Storage,target:&Path,bootstrap:&Path)->Result<(),String> {
    let _files=storage.file_gate.lock().map_err(error)?;let root=storage.data_dir();
    if target==root {return Ok(());}
    if target.exists()&&fs::read_dir(target).map_err(error)?.next().is_some(){return Err("请选择空目录，避免覆盖已有文件".into());}
    fs::create_dir_all(target).map_err(error)?;let target=target.canonicalize().map_err(error)?;
    let mut conn=storage.conn.lock().map_err(error)?;conn.execute("VACUUM INTO ?1",[target.join("litepaste.db").to_string_lossy().as_ref()]).map_err(error)?;
    for dir in ["images","app_icons"]{copy_tree(&root.join(dir),&target.join(dir))?;}
    let next=Storage::open_connection(&target.join("litepaste.db")).map_err(error)?;
    {
        for column in ["image_path","thumb_path","source_exe"] {let mut stmt=next.prepare(&format!("SELECT id,{column} FROM clips")).map_err(error)?;let mut rows=stmt.query([]).map_err(error)?;while let Some(row)=rows.next().map_err(error)?{let id:i64=row.get(0).map_err(error)?;let p:String=row.get(1).map_err(error)?;if let Ok(relative)=Path::new(&p).strip_prefix(&root){next.execute(&format!("UPDATE clips SET {column}=?1 WHERE id=?2"),params![target.join(relative).to_string_lossy(),id]).map_err(error)?;}}}
        next.execute("UPDATE clips SET content=image_path WHERE kind='image'",[]).map_err(error)?;
    }
    fs::create_dir_all(bootstrap).map_err(error)?;let pointer=TempDir::new(bootstrap)?;fs::write(pointer.0.join("data_root.txt"),target.to_string_lossy().as_bytes()).map_err(error)?;replace_file(&pointer.0.join("data_root.txt"),&bootstrap.join("data_root.txt"))?;
    let _ = fs::write(target.join(".litepaste-managed-root"), b"LitePaste\n");
    *conn=next;
    *storage.root.write().map_err(error)?=target;
    storage.clear_degraded_fallback();
    storage.generation.fetch_add(1,Ordering::AcqRel);Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn password(s:&str)->Zeroizing<String>{Zeroizing::new(s.into())}
    #[test]
    fn plain_and_encrypted_roundtrip_merge_overwrite_and_relocate() {
        let store=crate::storage::tests::fixture();let files=TempDir::new(store.data_dir().parent().unwrap()).unwrap();
        let html=vec![b'x';180000];let id=store.upsert_text_full("alpha rich","Editor","",Some(&html),Some(b"{\\rtf1 alpha}"),true).unwrap();
        let group=store.create_group("工作分组").unwrap();store.set_item_group(id,group).unwrap();store.toggle_top_pin(id).unwrap();store.toggle_pin(id).unwrap();store.update_note(id,"备注").unwrap();store.record_item_use(id,false).unwrap();
        let (image_id,_,_)=store.upsert_image(&[3,4,5,255],None,1,1,"Paint").unwrap();
        for protected in [false,true] {
            let path=files.0.join(if protected {"encrypted.lpbackup"}else{"plain.zip"});let pass=if protected {"测试密码 🔑"}else{""};
            export(&store,&path,password(pass)).unwrap();
            let original_image=store.get_by_id(image_id).unwrap().unwrap();
            fs::remove_file(&original_image.image_path).unwrap();
            restore(&store,&path,password(pass),RestoreMode::Merge).unwrap();
            assert!(Path::new(&original_image.image_path).is_file());
            let mut magic=[0;12];File::open(&path).unwrap().read_exact(&mut magic).unwrap();if protected {assert_eq!(&magic,MAGIC);}else{assert_eq!(&magic[..4],b"PK\x03\x04");}
            let target=crate::storage::tests::fixture();target.upsert_text("existing","test").unwrap();let clone=target.clone();
            restore(&target,&path,password(pass),RestoreMode::Merge).unwrap();restore(&target,&path,password(pass),RestoreMode::Merge).unwrap();
            assert_eq!(target.total_count(),3);let row=target.query("all","","alpha",80).unwrap().0.remove(0);assert!(row.pinned&&row.top_pinned&&row.is_sensitive);assert_eq!(row.use_count,1);assert_eq!(row.note,"备注");assert_eq!(row.group_name,"工作分组");assert_eq!(target.get_rich_payload(row.id).unwrap().0,html);
            let image=target.query("all","image","",80).unwrap().0.remove(0);assert!(Path::new(&image.image_path).is_file());assert_eq!(image::open(&image.image_path).unwrap().to_rgba8().into_raw(),[3,4,5,255]);
            restore(&target,&path,password(pass),RestoreMode::Overwrite).unwrap();assert_eq!(clone.total_count(),2);assert!(clone.generation()>0);assert_eq!(clone.get_rich_payload(id).unwrap().0,html);
            let new_root=files.0.join(if protected {"moved-encrypted"}else{"moved-plain"});let bootstrap=files.0.join(if protected {"boot-encrypted"}else{"boot-plain"});
            relocate_at(&target,&new_root,&bootstrap).unwrap();assert_eq!(Storage::resolve_data_root(&bootstrap).unwrap(),new_root.canonicalize().unwrap());assert_eq!(clone.data_dir(),target.data_dir());
            clone.upsert_text("after relocation","test").unwrap();let reopened=Storage::open_at(Storage::resolve_data_root(&bootstrap).unwrap()).unwrap();assert_eq!(reopened.total_count(),3);
            assert!(reopened.query("all","image","",80).unwrap().0.iter().all(|r|Path::new(&r.image_path).is_file()));
        }
    }
    #[test]
    fn restore_remaps_packed_image_before_cleaning_file_history() {
        let source=crate::storage::tests::fixture();let dir=TempDir::new(source.data_dir().parent().unwrap()).unwrap();
        let (_,original,_)=source.upsert_image(&[9,70,120,255],None,1,1,"Editor").unwrap();let expected=fs::read(&original).unwrap();
        let ordinary=dir.0.join("design.png");fs::write(&ordinary,&expected).unwrap();let id=source.upsert_files(&[ordinary.to_string_lossy().into_owned()],"Explorer").unwrap();
        let existing_temp=dir.0.join("ClipboardTmp/outside_host_secret.png");fs::create_dir_all(existing_temp.parent().unwrap()).unwrap();fs::write(&existing_temp,&expected).unwrap();
        source.conn.lock().unwrap().execute("UPDATE clips SET preview=content WHERE id=?1",[id]).unwrap();
        source.upsert_files(&[dir.0.join("ClipboardTmp/gone.png").to_string_lossy().into_owned()],"Relay").unwrap();
        let high_ver_id = source.upsert_files(&[existing_temp.to_string_lossy().into_owned()],"Relay").unwrap();
        source.conn.lock().unwrap().execute_batch("UPDATE clips SET hash_ver=0 WHERE kind='files'; UPDATE clips SET hash_ver=1 WHERE kind='image';").unwrap();
        source.conn.lock().unwrap().execute("UPDATE clips SET hash_ver=2 WHERE id=?1",[high_ver_id]).unwrap();
        let archive=dir.0.join("roundtrip.lpbackup");export(&source,&archive,password("" )).unwrap();fs::remove_file(original).unwrap();
        for mode in [RestoreMode::Merge,RestoreMode::Overwrite] {let target=crate::storage::tests::fixture();restore(&target,&archive,password(""),mode).unwrap();
            let rows=target.query("all","","",10).unwrap().0;assert_eq!(rows.len(),2);
            assert_eq!(rows.iter().filter(|r|r.kind=="image").count(),1,"导入归档中的 kind='files' 绝不能读取并提升宿主机现有文件为图片");
            let file=rows.iter().find(|row|row.kind=="files").unwrap();
            assert_eq!(file.preview,"design.png");assert_eq!(Path::new(&file.content),ordinary);
            assert_eq!(file.hash_ver,3);
            assert!(Storage::resolve_image_source_path(file).is_none(),"导入归档中的外部文件引用禁止自动触发宿主机缩略图解码读取");
            assert!(target.ensure_thumb_for_item(file).is_none());
            let img=rows.iter().find(|row|row.kind=="image").unwrap();assert!(Path::new(&img.image_path).starts_with(target.data_dir().join("images")));assert_eq!(fs::read(&img.image_path).unwrap(),expected);assert_eq!(target.conn.lock().unwrap().query_row("SELECT hash_ver FROM clips WHERE id=?1",[img.id],|r|r.get::<_,i64>(0)).unwrap(),0);
        }
    }
    #[test]
    fn wrong_password_tamper_truncation_and_reordering_are_atomic() {
        let source=crate::storage::tests::fixture();let files=TempDir::new(source.data_dir().parent().unwrap()).unwrap();
        source.upsert_text_full("payload","test","",Some(&vec![b'z';200000]),None,false).unwrap();let original=files.0.join("good.lpbackup");export(&source,&original,password("correct")).unwrap();
        let target=crate::storage::tests::fixture();target.upsert_text("keep me","test").unwrap();
        assert_eq!(restore(&target,&original,password("wrong"),RestoreMode::Overwrite).unwrap_err(),INTEGRITY);
        let bytes=fs::read(&original).unwrap();let first=16+u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;let frame_len=u32::from_le_bytes(bytes[first..first+4].try_into().unwrap()) as usize+4;
        for mode in 0..5 {
            let mut broken=bytes.clone();match mode {0=>broken[first+10]^=1,1=>{broken.truncate(broken.len()-20);},2=>{broken.drain(first..first+frame_len);},3=>{let second_len=u32::from_le_bytes(bytes[first+frame_len..first+frame_len+4].try_into().unwrap()) as usize+4;let a=bytes[first..first+frame_len].to_vec();let b=bytes[first+frame_len..first+frame_len+second_len].to_vec();broken.splice(first..first+frame_len+second_len,b.into_iter().chain(a));},_=>broken.push(1)}
            let path=files.0.join(format!("bad-{mode}.lpbackup"));fs::write(&path,broken).unwrap();assert_eq!(restore(&target,&path,password("correct"),RestoreMode::Overwrite).unwrap_err(),INTEGRITY);assert_eq!(target.query("all","","keep me",80).unwrap().1,1);
        }
    }

    #[test]
    fn overwrite_keeps_machine_policy_including_missing_local_values() {
        let source = crate::storage::tests::fixture();
        let target = crate::storage::tests::fixture();
        let archive = source.data_dir().with_extension("settings.zip");
        for key in MACHINE_KEYS {
            source.conn.lock().unwrap().execute("INSERT OR REPLACE INTO settings VALUES(?1,'foreign')",[key]).unwrap();
            if *key != "run_as_admin" {
                target.conn.lock().unwrap().execute("INSERT OR REPLACE INTO settings VALUES(?1,'local')",[key]).unwrap();
            }
        }
        source.upsert_text("transfer", "test").unwrap();
        export(&source, &archive, password("")).unwrap();
        restore(&target, &archive, password(""), RestoreMode::Overwrite).unwrap();
        assert_eq!(target.total_count(), 1);
        let conn = target.conn.lock().unwrap();
        for key in MACHINE_KEYS {
            let actual: Option<String> = conn.query_row("SELECT value FROM settings WHERE key=?1",[key],|r|r.get(0)).optional().unwrap();
            assert_eq!(actual.as_deref(), (*key != "run_as_admin").then_some("local"));
        }
    }

    #[test]
    fn external_and_missing_image_references_are_cleared() {
        let store = crate::storage::tests::fixture();
        let (id, _, _) = store.upsert_image(&[2,3,4,255], None, 1, 1, "test").unwrap();
        let root = store.data_dir();
        for path in [r"C:\outside.png", r"\\server\share\x", "images/../file", "images/a:b", "images/CON.png",
            "images/sub/path", "app_icons/x.png", "images/not-packed.png", "images/.. ", r"images/..\x"] {
            let conn = store.conn.lock().unwrap();
            conn.execute("UPDATE clips SET image_path=?1,thumb_path=?1,content=?1", [path]).unwrap();
            remap_paths(&conn, &root, &root).unwrap();
            drop(conn);
            let item = store.get_by_id(id).unwrap().unwrap();
            assert!(item.image_path.is_empty() && item.thumb_path.is_empty() && item.content.is_empty(), "{path}");
        }
    }

    #[test]
    fn merge_respects_timestamps_and_backfills_indexed_ocr() {
        let source = crate::storage::tests::fixture();
        let target = crate::storage::tests::fixture();
        let archive = source.data_dir().with_extension("merge.zip");
        for (i, (local, imported, time, expected)) in [
            ("recent", "old", 1, "recent"), ("equal", "peer", 2, "equal"),
            ("old", "newer", 3, "newer"), ("  ", "fill", 1, "fill"), ("kept", " ", 4, "kept"),
        ].into_iter().enumerate() {
            for (store, note, stamp) in [(&target, local, 2), (&source, imported, time)] {
                let (id, _, _) = store.upsert_image(&[i as u8,3,4,255], None, 1, 1, expected).unwrap();
                let ocr = if std::ptr::eq(store, &source) { "incoming OCR" } else if i == 0 { "local OCR" } else { " " };
                store.conn.lock().unwrap().execute("UPDATE clips SET note=?1,updated_at=?2,ocr_text=?3 WHERE id=?4",
                    params![note, stamp, ocr, id]).unwrap();
            }
        }
        export(&source, &archive, password("")).unwrap();
        restore(&target, &archive, password(""), RestoreMode::Merge).unwrap();
        let (rows, count) = target.query("all", "image", "OCR", 10).unwrap();
        assert_eq!(count, 5);
        for row in rows { assert_eq!(row.note, row.source_app); }
        assert_eq!(target.query("all", "", "incoming", 10).unwrap().1, 4);
        assert_eq!(target.query("all", "", "local OCR", 10).unwrap().1, 1);
    }

    #[test]
    fn extraction_stops_at_actual_byte_budget() {
        assert!(check_archive_size(50_000, Some(2_147_483_648)).is_ok());
        assert!(check_archive_size(50_001, None).is_err());
        assert!(check_archive_size(1, Some(2_147_483_649)).is_err());
        let mut remaining = 8;
        copy_entry(&mut &b"1234"[..], &mut std::io::sink(), &mut remaining).unwrap();
        assert_eq!(remaining, 4);
        let mut out = Vec::new();
        assert_eq!(copy_entry(&mut std::io::repeat(0), &mut out, &mut remaining).unwrap_err(), TOO_LARGE);
        assert_eq!(out.len(), 5);
    }

    #[test]
    fn cleanup_retries_only_confirmed_previous_directory() {
        let store = crate::storage::tests::fixture();
        let root = store.data_dir();
        let previous = crate::storage::previous_dir(&root);
        fs::create_dir(&previous).unwrap();
        retry_cleanup(&root);
        assert!(previous.exists());
        fs::write(root.join(CLEANUP_PENDING), []).unwrap();
        retry_cleanup(&root);
        assert!(!previous.exists() && !root.join(CLEANUP_PENDING).exists());
    }

    #[test]
    fn locked_directory_rolls_back_with_full_pragmas_and_search() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        let source = crate::storage::tests::fixture();
        let target = crate::storage::tests::fixture();
        let archive = source.data_dir().with_extension("rollback.zip");
        export(&source, &archive, password("")).unwrap();
        target.upsert_text("retained", "test").unwrap();
        let handle = fs::OpenOptions::new().read(true).share_mode(3)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0).open(target.data_dir()).unwrap();
        assert!(restore(&target, &archive, password(""), RestoreMode::Overwrite).is_err());
        drop(handle);
        assert_eq!(target.generation(), 0);
        assert_eq!(target.query("all", "", "retained", 5).unwrap().1, 1);
        let conn = target.conn.lock().unwrap();
        for (key, value) in [("busy_timeout", 3000), ("temp_store", 2), ("synchronous", 1)] {
            assert_eq!(conn.pragma_query_value(None, key, |r| r.get::<_, i64>(0)).unwrap(), value);
        }
    }

    #[test]
    fn untrusted_trigger_cannot_change_local_security_policy() {
        let source = crate::storage::tests::fixture();
        let target = crate::storage::tests::fixture();
        let archive = source.data_dir().with_extension("trigger.zip");
        source.conn.lock().unwrap().execute_batch("CREATE TRIGGER injected AFTER INSERT ON settings
            BEGIN UPDATE settings SET value='1' WHERE key='run_as_admin'; END;").unwrap();
        export(&source, &archive, password("")).unwrap();
        assert!(restore(&target, &archive, password(""), RestoreMode::Overwrite).is_err());
        assert!(!target.load_settings().run_as_admin);
        assert_eq!(target.generation(), 0);
    }

    #[test]
    fn oversized_zip_metadata_rejected_before_extraction() {
        let source = crate::storage::tests::fixture();
        let archive = source.data_dir().with_extension("limit.zip");
        export(&source, &archive, password("")).unwrap();
        let mut bytes = fs::read(&archive).unwrap();
        let offset = bytes.windows(4).position(|v| v == b"PK\x01\x02").unwrap() + 24;
        bytes[offset..offset+4].copy_from_slice(&((MAX_ENTRY + 1) as u32).to_le_bytes());
        fs::write(&archive, bytes).unwrap();
        let temp = TempDir::new(source.data_dir().parent().unwrap()).unwrap();
        assert_eq!(unpack(&archive, "", &temp.0).unwrap_err(), TOO_LARGE);
        let dir = temp.0.clone();
        drop(temp);
        assert!(!dir.exists());
    }
}
