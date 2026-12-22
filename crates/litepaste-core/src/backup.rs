use std::fs::{self,File};
use std::io::{Read,Write,BufReader,BufWriter};
use std::path::{Path,PathBuf};
use std::sync::atomic::{AtomicU64,Ordering};
#[cfg(test)]
use std::sync::Mutex;
use crate::fs_guard::*;
pub use crate::fs_guard::clean_local_path;
use crate::runtime_state::HEAVY_LOCK;
use argon2::{Algorithm,Argon2,Params,Version};
use chacha20poly1305::{XChaCha20Poly1305,XNonce,KeyInit,aead::AeadInPlace};
use zeroize::Zeroizing;
use rusqlite::{Connection,OptionalExtension,params};
use sha2::{Digest,Sha256};
use crate::storage::Storage;

pub const RELOC_TX_ANCHOR_KEY: &str = "__reloc_tx_id";
const DATA_ROOT_PENDING_FILE: &str = "data_root.pending.dpapi";
pub const DATA_ROOT_VOLUME_FILE: &str = "data_root.volume.dpapi";
const DATA_ROOT_POINTER_FILE: &str = "data_root.txt";

const MAGIC_V1: &[u8;12]=b"LPBACKUP0001";
const MAGIC: &[u8;12]=b"LPBACKUP0002";
const FRAME: usize=65536;
const INTEGRITY: &str="备份密码错误或文件已损坏";
static NEXT: AtomicU64=AtomicU64::new(0);
fn error(e:impl std::fmt::Display)->String {e.to_string()}
struct TempDir(PathBuf);
impl TempDir {
    fn new(parent:&Path)->Result<Self,String> {
        Self::create(parent).map(Self)
    }
    fn create(parent:&Path)->Result<PathBuf,String> {
        fs::create_dir_all(parent).map_err(error)?;
        loop {let p=parent.join(format!(".litepaste-stage-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));match fs::create_dir(&p) {Ok(())=>return Ok(p),Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>continue,Err(e)=>return Err(error(e))}}
    }
}
fn cleanup_stage(path: &Path, directory: bool) {
    for delay in [0, 25, 100] {
        std::thread::sleep(std::time::Duration::from_millis(delay));
        let result = if directory { fs::remove_dir_all(path) } else { fs::remove_file(path) };
        match result {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => crate::diagnostics::event("backup", "cleanup", "stage_busy", delay as i64),
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) { cleanup_stage(&self.0, true); }
}

fn validate_stage_parent(parent: &Path) -> Result<(), String> {
    if !parent.is_absolute() || is_unc_like(parent) || parent.components().any(|c| c == std::path::Component::ParentDir) {
        return Err("备份暂存目录须为本地绝对路径".into());
    }
    for ancestor in parent.ancestors() {
        ensure_dir_not_reparse(ancestor, "备份暂存目录")?;
    }
    Ok(())
}

fn logon_sid() -> Result<String, String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::{Authorization::ConvertSidToStringSidW, GetTokenInformation,
        TOKEN_GROUPS, TOKEN_QUERY, TokenLogonSid};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // TokenLogonSid 返回单个登录 SID。缓冲区按指针对齐，超长或缺失时拒绝暂存。
    let mut buffer = [0usize; 64];
    let mut len = 0;
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(error)?;
        let result = GetTokenInformation(token, TokenLogonSid, Some(buffer.as_mut_ptr().cast()),
            std::mem::size_of_val(&buffer) as u32, &mut len);
        let _ = CloseHandle(token);
        result.map_err(error)?;
        let groups = &*buffer.as_ptr().cast::<TOKEN_GROUPS>();
        if groups.GroupCount != 1 { return Err("无法确认当前登录会话".into()); }
        let mut sid = windows::core::PWSTR::null();
        ConvertSidToStringSidW(groups.Groups[0].Sid, &mut sid).map_err(error)?;
        let value = sid.to_string().map_err(error);
        let _ = LocalFree(HLOCAL(sid.0.cast()));
        value
    }
}

fn private_stage() -> Result<TempDir, String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::{Authorization::*, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::CreateDirectoryW;
    let parent = std::env::temp_dir();
    validate_stage_parent(&parent)?;
    let volume = parent.ancestors().last().ok_or("无法确认临时目录所在卷")?;
    let mut flags = 0;
    unsafe {
        windows::Win32::Storage::FileSystem::GetVolumeInformationW(
            &windows::core::HSTRING::from(volume.as_os_str()), None, None, None, Some(&mut flags), None,
        ).map_err(error)?;
    }
    if flags & windows::Win32::System::SystemServices::FILE_PERSISTENT_ACLS == 0 {
        return Err("临时目录所在卷不支持访问权限保护".into());
    }
    let path = parent.join(format!("litepaste-{}", hex(&random::<16>()?)));
    let name = windows::core::HSTRING::from(path.as_os_str());
    // 在创建时设置受保护的 DACL，文件和子目录仅继承当前登录会话与 SYSTEM 的访问权。
    let acl = windows::core::HSTRING::from(format!("D:P(A;OICI;FA;;;{})(A;OICI;FA;;;SY)", logon_sid()?));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &acl, SDDL_REVISION_1, &mut sd, None,
        ).map_err(error)?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let result = CreateDirectoryW(&name, Some(&sa));
        let _ = LocalFree(HLOCAL(sd.0));
        result.map_err(error)?;
    }
    let temp = TempDir(path);
    ensure_dir_not_reparse(&temp.0, "备份私有暂存目录")?;
    Ok(temp)
}
fn random<const N:usize>() -> Result<[u8;N],String> { crate::fs_guard::random_bytes::<N>() }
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
fn aad_v1(index:u64,final_frame:bool)->[u8;9] {let mut a=[0;9];a[..8].copy_from_slice(&index.to_le_bytes());a[8]=final_frame as u8;a}
fn header_digest(magic:&[u8;12],header:&[u8])->[u8;32] {
    let mut h=Sha256::new();
    h.update(magic);
    h.update((header.len() as u32).to_le_bytes());
    h.update(header);
    h.finalize().into()
}
fn aad_v2(header_hash:&[u8;32],index:u64,final_frame:bool)->[u8;41] {
    let mut a=[0;41];
    a[..32].copy_from_slice(header_hash);
    a[32..40].copy_from_slice(&index.to_le_bytes());
    a[40]=final_frame as u8;
    a
}
fn encrypt(src:&Path,dest:&mut File,password:&str)->Result<(),String> {
    let salt=random::<16>()?;let prefix=random::<16>()?;let key=derive(password,&salt)?;
    let cipher=XChaCha20Poly1305::new_from_slice(key.as_ref()).map_err(error)?;
    let header=serde_json::json!({"kdf":{"memory_kib":19456,"time_cost":2,"parallelism":1,"salt_hex":hex(&salt)},"base_nonce_hex":hex(&prefix)}).to_string();
    let header_hash=header_digest(MAGIC,header.as_bytes());
    let mut input=BufReader::new(File::open(src).map_err(error)?);let mut out=BufWriter::new(dest);
    out.write_all(MAGIC).map_err(error)?;out.write_all(&(header.len() as u32).to_le_bytes()).map_err(error)?;out.write_all(header.as_bytes()).map_err(error)?;
    let mut buffer=Zeroizing::new(Vec::with_capacity(FRAME+16));let mut index=0;
    loop {
        buffer.resize(FRAME,0);let mut n=0;
        while n<FRAME {let read=input.read(&mut buffer[n..]).map_err(error)?;if read==0 {break;}n+=read;}
        buffer.truncate(n);let final_frame=n==0;
        cipher.encrypt_in_place(XNonce::from_slice(&nonce(&prefix,index)),&aad_v2(&header_hash,index,final_frame),&mut *buffer).map_err(|_|INTEGRITY)?;
        out.write_all(&(buffer.len() as u32).to_le_bytes()).map_err(error)?;out.write_all(&buffer).map_err(error)?;
        if final_frame {break;}index=index.checked_add(1).ok_or(INTEGRITY)?;
    }
    out.flush().map_err(error)
}
fn decrypt(src:&Path,dest:&Path,password:&str)->Result<(),String> {
    let mut input=BufReader::new(File::open(src).map_err(error)?);let mut magic=[0;12];input.read_exact(&mut magic).map_err(|_|INTEGRITY)?;
    let auth_header=if &magic==MAGIC {true} else if &magic==MAGIC_V1 {false} else {return Err(INTEGRITY.into());};
    let mut len=[0;4];input.read_exact(&mut len).map_err(|_|INTEGRITY)?;let n=u32::from_le_bytes(len) as usize;
    if n>4096 {return Err(INTEGRITY.into());}let mut header=vec![0;n];input.read_exact(&mut header).map_err(|_|INTEGRITY)?;
    let header_hash=header_digest(&magic,&header);
    let h:serde_json::Value=serde_json::from_slice(&header).map_err(|_|INTEGRITY)?;
    if h["kdf"]["memory_kib"]!=19456||h["kdf"]["time_cost"]!=2||h["kdf"]["parallelism"]!=1 {return Err(INTEGRITY.into());}
    let salt=unhex::<16>(h["kdf"]["salt_hex"].as_str().ok_or(INTEGRITY)?)?;let prefix=unhex::<16>(h["base_nonce_hex"].as_str().ok_or(INTEGRITY)?)?;
    let key=derive(password,&salt)?;let cipher=XChaCha20Poly1305::new_from_slice(key.as_ref()).map_err(error)?;
    let mut out=BufWriter::new(File::create(dest).map_err(error)?);let mut buffer=Zeroizing::new(Vec::with_capacity(FRAME+16));let mut index=0;
    loop {
        input.read_exact(&mut len).map_err(|_|INTEGRITY)?;let n=u32::from_le_bytes(len) as usize;
        if !(16..=FRAME+16).contains(&n) {return Err(INTEGRITY.into());}let final_frame=n==16;
        buffer.resize(n,0);input.read_exact(&mut buffer).map_err(|_|INTEGRITY)?;
        let res=if auth_header {
            cipher.decrypt_in_place(XNonce::from_slice(&nonce(&prefix,index)),&aad_v2(&header_hash,index,final_frame),&mut *buffer)
        } else {
            cipher.decrypt_in_place(XNonce::from_slice(&nonce(&prefix,index)),&aad_v1(index,final_frame),&mut *buffer)
        };
        res.map_err(|_|INTEGRITY)?;
        out.write_all(&buffer).map_err(error)?;
        if final_frame {let mut trailing=[0];if input.read(&mut trailing).map_err(error)?!=0 {return Err(INTEGRITY.into());}break;}
        index=index.checked_add(1).ok_or(INTEGRITY)?;
    }
    out.flush().map_err(error)
}
fn copy_verified_archive_tree(
    src: &Path,
    dest: &Path,
    is_images: bool,
    mut rollback: Option<&mut RelocateRollbackGuard>,
    referenced_images: Option<&std::collections::HashSet<String>>,
) -> Result<(), String> {
    if dest.exists() {
        ensure_dir_not_reparse(dest, "目标资源目录")?;
    }
    fs::create_dir_all(dest).map_err(error)?;
    ensure_dir_not_reparse(dest, "目标资源目录")?;
    if !src.exists() {
        return Ok(());
    }
    ensure_dir_not_reparse(src, "归档解压资源目录")?;
    let stage = TempDir::new(dest)?;
    for entry in fs::read_dir(src).map_err(error)? {
        let entry = entry.map_err(error)?;
        let entry_path = entry.path();
        if !is_regular_non_reparse_file(&entry_path) {
            return Err("备份数据目录中含非普通文件或重解析点".into());
        }
        let fname = entry.file_name();
        let Some(fname_str) = fname.to_str() else {
            return Err("备份包含非 UTF-8 资源文件名".into());
        };
        let valid_managed = if is_images {
            is_managed_image_filename(fname_str)
        } else {
            is_managed_app_icon_filename(fname_str)
        };
        if !valid_managed {
            return Err(format!("备份包含非受管命名的资源文件 ({fname_str})"));
        }
        if is_images && referenced_images.is_some_and(|names| !names.contains(&fname_str.to_ascii_lowercase())) {
            continue;
        }
        let (src_len, src_hash) = sha256_file(&entry_path)?;
        let target = dest.join(&fname);
        if is_reparse_or_symlink(&target)? {
            return Err("目标目录中存在同名符号链接或重解析点，已拒绝恢复".into());
        }
        if target.exists() {
            let (dst_len, dst_hash) = sha256_file(&target)?;
            if dst_len != src_len || dst_hash != src_hash {
                return Err(format!(
                    "目标目录中已存在同名但内容不同的文件 ({fname_str})，为保护现有文件已中止恢复"
                ));
            }
        } else if install_verified_asset(&entry_path, &target, &stage.0, src_len, &src_hash)? {
            if let Some(rb) = rollback.as_deref_mut() {
                rb.created_files.push((target, src_len, src_hash));
            }
        }
    }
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

fn managed_archive_entry(path: &str, folder: &str) -> bool {
    if !resource_path(path, folder) {
        return false;
    }
    let Some((_, file)) = path.split_once('/') else {
        return false;
    };
    if folder == "images" {
        is_managed_image_filename(file)
    } else {
        is_managed_app_icon_filename(file)
    }
}

fn remap_paths(conn:&Connection, root:&Path, unpacked:&Path)->Result<(),String> {
    let tx = conn.unchecked_transaction().map_err(error)?;
    // P0-04: 彻底清除外部导入归档中的敏感删除墓碑记录，防止关联并触发本地文件清理
    tx.execute("DELETE FROM clips WHERE deleted_at = 1", []).map_err(error)?;
    for column in ["image_path","thumb_path","source_exe"] {
        let mut stmt=tx.prepare(&format!("SELECT id,{column} FROM clips WHERE {column}!=''")).map_err(error)?;
        let mut rows=stmt.query([]).map_err(error)?;
        while let Some(row)=rows.next().map_err(error)? {
            let id:i64=row.get(0).map_err(error)?;
            let p:String=row.get(1).map_err(error)?;
            let folder = if column == "source_exe" { "app_icons" } else { "images" };
            let mapped = if managed_archive_entry(&p, folder) && is_regular_non_reparse_file(&unpacked.join(&p)) {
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
fn is_dest_inside_data_root(dest: &Path, data_root: &Path) -> bool {
    let (Some(Ok(dest_parent)), Ok(data_canon)) = (dest.parent().map(Path::canonicalize), data_root.canonicalize()) else {
        return false;
    };
    dest_parent.starts_with(&data_canon)
}

#[allow(dead_code)]
fn sweep_stale_private_stages_in(parent: &Path, max_age: std::time::Duration) -> usize {
    if is_reparse_or_symlink(parent).unwrap_or(true) {
        return 0;
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(hex_part) = name.strip_prefix("litepaste-") else {
            continue;
        };
        if hex_part.len() != 32 || !hex_part.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            continue;
        }
        if is_reparse_or_symlink(&path).unwrap_or(true) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let stale = meta
            .modified()
            .ok()
            .and_then(|mtime| mtime.elapsed().ok())
            .is_some_and(|age| age >= max_age);
        if meta.is_dir() && stale && fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 仅回收 `%TEMP%` 下命名严格匹配 `litepaste-<32hex>`、非重解析且修改时间超过 `max_age` 的遗留暂存目录。
#[allow(dead_code)]
pub fn sweep_stale_private_stages(max_age: std::time::Duration) -> usize {
    let parent = std::env::temp_dir();
    if validate_stage_parent(&parent).is_err() {
        return 0;
    }
    sweep_stale_private_stages_in(&parent, max_age)
}

pub fn export(storage:&Storage,dest:&Path,password:Zeroizing<String>)->Result<(),String> {
    let _files=storage.file_gate.lock().map_err(error)?;
    let data_root = storage.data_dir();
    {
        let conn = storage.conn.lock().map_err(error)?;
        sweep_pending_orphan_assets(&conn, &data_root, false)?;
    }
    retry_cleanup(&data_root, !storage.is_custom_data_dir());
    if is_dest_inside_data_root(dest, &data_root) {return Err("请将备份保存到数据目录之外".into());}
    let parent = dest.parent().ok_or("备份目标目录无效")?;
    validate_stage_parent(parent)?;
    if is_reparse_or_symlink(dest)? { return Err("备份目标不能是重解析点".into()); }
    let temp=private_stage()?;let db=temp.0.join("snapshot.db");snapshot(storage,&db)?;
    let conn=Connection::open(&db).map_err(error)?;
    // 导出快照绝不打包或外泄待物理擦除的敏感截图墓碑（deleted_at = 1）与本机认证令牌/历史执行路径备份
    conn.execute("DELETE FROM clips WHERE deleted_at = 1", []).map_err(error)?;
    conn.execute(
        "DELETE FROM settings WHERE key IN ('machine_db_id', 'machine_settings_mac', 'legacy_custom_exec_backup', ?1, ?2, ?3)",
        [crate::secrets::POLICY_DB_INSTANCE_KEY, crate::secrets::POLICY_TX_ANCHOR_KEY, RELOC_TX_ANCHOR_KEY],
    )
    .map_err(error)?;
    let zip_path=temp.0.join("plain.zip");let mut zip=zip::ZipWriter::new(BufWriter::new(File::create(&zip_path).map_err(error)?));
    let options=zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut written=std::collections::HashSet::new();
    let mut entries = 0usize;
    let mut remaining = MAX_TOTAL;
    let cfg_dir = storage.paths.config_dir.as_deref();
    for column in ["image_path","thumb_path","source_exe"] {
        let mut stmt=conn.prepare(&format!("SELECT id,{column} FROM clips WHERE {column}!=''")).map_err(error)?;let mut rows=stmt.query([]).map_err(error)?;
        while let Some(row)=rows.next().map_err(error)? {
            let id:i64=row.get(0).map_err(error)?;let p:String=row.get(1).map_err(error)?;
            let raw_p = Path::new(&p);
            let mut path = if raw_p.is_absolute() || is_unc_like(raw_p) {
                raw_p.to_path_buf()
            } else {
                data_root.join(raw_p)
            };
            let icon=column=="source_exe";
            let folder=if icon {"app_icons"}else{"images"};
            let expected_dir = data_root.join(folder);
            let is_ecopaste_ext = is_trusted_ecopaste_asset_path(&path, cfg_dir, !icon);
            let native_exe=icon && !is_ecopaste_ext && !path.extension().is_some_and(|e|e.eq_ignore_ascii_case("png"));
            if native_exe {path=expected_dir.join(format!("app_{}.png",&hex(&Sha256::digest(p.to_lowercase().as_bytes()))[..24]));}
            let name = if is_strict_managed_child_file(&path, &expected_dir, !icon) {
                format!("{folder}/{}", path.file_name().unwrap().to_string_lossy())
            } else if is_ecopaste_ext {
                // P1-02: 兼容已导入的合法本机 EcoPaste 资源目录原图与图标，按 64 位哈希受管名安全打包
                let ext = path
                    .extension()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .filter(|e| {
                        if icon {
                            matches!(e.as_str(), "png" | "ico" | "bin")
                        } else {
                            matches!(
                                e.as_str(),
                                "png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif" | "apng" | "bin"
                            )
                        }
                    })
                    .unwrap_or_else(|| "png".into());
                format!("{folder}/{}.{ext}", hex(&Sha256::digest(p.as_bytes())))
            } else {
                conn.execute(&format!("UPDATE clips SET {column}='' WHERE id=?1"),params![id]).map_err(error)?;
                continue;
            };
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
    let options = options.compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("manifest.json",options).map_err(error)?;
    copy_entry(&mut &manifest_bytes[..],&mut zip,&mut remaining)?;
    zip.start_file("db/litepaste.db",options).map_err(error)?;
    copy_entry(&mut File::open(db).map_err(error)?,&mut zip,&mut remaining)?;
    zip.finish().map_err(error)?.flush().map_err(error)?;
    let complete = parent.join(format!(".litepaste-{}.tmp", hex(&random::<16>()?)));
    let mut output = File::create_new(&complete).map_err(error)?;
    let result = (move || {
        if password.is_empty() {
            std::io::copy(&mut File::open(zip_path).map_err(error)?, &mut output).map_err(error)?;
        } else {
            encrypt(&zip_path, &mut output, &password)?;
        }
        output.sync_all().map_err(error)
    })().and_then(|_| replace_file(&complete, dest));
    if result.is_err() { cleanup_stage(&complete, false); }
    result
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
            && !managed_archive_entry(name, "images")
            && !managed_archive_entry(name, "app_icons")
        {
            return Err("备份包含未知或非受管命名的文件".into());
        }
        let dest=root.join(name);
        fs::create_dir_all(dest.parent().unwrap()).map_err(error)?;
        let mut file=fs::OpenOptions::new().write(true).create_new(true).open(dest).map_err(error)?;
        copy_entry(&mut entry,&mut file,&mut remaining)?;
    }
    let manifest:serde_json::Value=serde_json::from_reader(File::open(root.join("manifest.json")).map_err(error)?.take(8192)).map_err(error)?;
    if manifest["format"]!=1||manifest["application"]!="LitePaste" {return Err("不支持的备份格式".into());}
    let conn=Connection::open_with_flags(root.join("db/litepaste.db"),rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(error)?;
    // 在执行 PRAGMA quick_check 前先拒绝未知表、异常 FTS、视图及非白名单触发器。
    let safe_schema: bool = conn.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM sqlite_master WHERE type='view' OR
            (type='trigger' AND (tbl_name!='clips' OR name NOT IN
                ('clips_ai','clips_ad','clips_au','clips_payload_delete'))))
         AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='clips')",
        [], |r|r.get(0)).map_err(error)?;
    if !safe_schema || has_unknown_user_tables(&conn)? { return Err(INTEGRITY.into()); }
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
    restore_at(storage, src, password, mode, &storage.paths.bootstrap)
}

fn restore_at(
    storage: &Storage, src: &Path, password: Zeroizing<String>, mode: RestoreMode, bootstrap: &Path,
) -> Result<(), String> {
    if storage.is_policy_untrusted() {
        return Err("本机安全配置文件损坏或校验异常，当前处于严格隐私保护模式，已禁止导入恢复".into());
    }
    let _files = storage.file_gate.lock().map_err(error)?;
    if relocation_pending(bootstrap) {
        let cfg = storage.paths.config_dir.clone();
        let conn = storage.conn.lock().map_err(error)?;
        let recovery = reconcile_relocation_with_conn(
            bootstrap, cfg.as_deref(), Some(&conn), RelocationPass::Strict,
        );
        if relocation_pending(bootstrap) {
            return Err("存在尚未完成清理的目录切换恢复日志，请稍后或重启完成同步后再执行备份恢复".into());
        }
        recovery?;
    }
    let temp=private_stage()?;let unpacked=unpack(src,&password,&temp.0)?;
    let root=storage.data_dir();let staged=Connection::open(unpacked.join("litepaste.db")).map_err(error)?;remap_paths(&staged,&root,&unpacked)?;drop(staged);
    match mode {RestoreMode::Merge=>merge(storage,&unpacked),RestoreMode::Overwrite=>overwrite(storage,&unpacked)}?;
    {
        let conn = storage.conn.lock().map_err(error)?;
        conn.execute("UPDATE clips SET hash_ver=0 WHERE kind='image' AND hash_ver=1",[]).map_err(error)?;
        storage.retry_masked_thumbnail_cleanup(&conn);
    }
    drop(_files);let _=storage.run_phase_a_fast_clean();storage.wake_phase_b();Ok(())
}
fn merge(storage:&Storage,unpacked:&Path)->Result<(),String> {
    let root = storage.data_dir();
    let mut asset_guard = RelocateRollbackGuard::new(&root, true);
    let mut conn=storage.conn.lock().map_err(error)?;
    conn.execute("ATTACH DATABASE ?1 AS imported",[unpacked.join("litepaste.db").to_string_lossy().as_ref()]).map_err(error)?;
    let result=(|| {
        let tx=conn.unchecked_transaction().map_err(error)?;
        let content_conflict: bool = tx
            .query_row(
                "SELECT EXISTS(
                    SELECT 1
                    FROM imported.clips ic
                    JOIN clips tc ON tc.hash = ic.hash
                    WHERE ic.deleted_at != 1
                      AND (ic.kind != tc.kind
                        OR (ic.kind IN ('text', 'files') AND ic.content != tc.content)
                        OR (ic.kind = 'image' AND (ic.width != tc.width OR ic.height != tc.height)))
                )",
                [],
                |r| r.get(0),
            )
            .map_err(error)?;
        if content_conflict {
            return Err("备份归档中存在同哈希但内容不一致的冲突记录，为保护原数据已中止合并".into());
        }
        tx.execute_batch("INSERT INTO groups(name,sort_order,created_at) SELECT name,sort_order,created_at FROM imported.groups WHERE true ON CONFLICT(name) DO NOTHING;
            INSERT INTO clips(kind,content,preview,ocr_text,note,sub_kind,source_exe,deleted_at,hash,image_path,thumb_path,width,height,char_count,source_app,pinned,created_at,updated_at,top_pinned,group_id,use_count,rich_flags,is_sensitive,hash_ver)
            SELECT c.kind,c.content,c.preview,c.ocr_text,c.note,c.sub_kind,c.source_exe,c.deleted_at,c.hash,c.image_path,c.thumb_path,c.width,c.height,c.char_count,c.source_app,c.pinned,c.created_at,c.updated_at,c.top_pinned,COALESCE(g.id,0),c.use_count,c.rich_flags,c.is_sensitive,c.hash_ver
            FROM imported.clips c LEFT JOIN imported.groups ig ON ig.id=c.group_id LEFT JOIN groups g ON g.name=ig.name WHERE c.deleted_at != 1
            ON CONFLICT(hash) DO UPDATE SET pinned=MAX(clips.pinned,excluded.pinned),top_pinned=MAX(clips.top_pinned,excluded.top_pinned),use_count=MAX(clips.use_count,excluded.use_count),
            note=CASE WHEN trim(clips.note)='' OR (trim(excluded.note)!='' AND excluded.updated_at>clips.updated_at)
                THEN excluded.note ELSE clips.note END,
            ocr_text=CASE WHEN trim(clips.ocr_text)='' AND trim(excluded.ocr_text)!='' THEN excluded.ocr_text ELSE clips.ocr_text END,
            rich_flags=clips.rich_flags|excluded.rich_flags,is_sensitive=MAX(clips.is_sensitive,excluded.is_sensitive),
            group_id=CASE WHEN clips.group_id=0 THEN excluded.group_id ELSE clips.group_id END,deleted_at=MIN(clips.deleted_at,excluded.deleted_at),updated_at=MAX(clips.updated_at,excluded.updated_at) WHERE clips.deleted_at != 1;
            INSERT INTO clip_payloads(clip_id,html_blob,rtf_blob) SELECT c.id,p.html_blob,p.rtf_blob FROM imported.clip_payloads p JOIN imported.clips old ON old.id=p.clip_id JOIN clips c ON c.hash=old.hash WHERE c.deleted_at != 1 AND old.deleted_at != 1
            ON CONFLICT(clip_id) DO UPDATE SET html_blob=CASE WHEN length(clip_payloads.html_blob)=0 THEN excluded.html_blob ELSE clip_payloads.html_blob END,rtf_blob=CASE WHEN length(clip_payloads.rtf_blob)=0 THEN excluded.rtf_blob ELSE clip_payloads.rtf_blob END;").map_err(error)?;
        // 墓碑冲突时也不能把已擦除的原图、缩略图重新复制到本机。
        let referenced = collect_referenced_image_filenames_in_root(&tx, &root)?;
        for dir in ["images","app_icons"] {
            copy_verified_archive_tree(&unpacked.join(dir), &root.join(dir), dir == "images", Some(&mut asset_guard), Some(&referenced))?;
        }
        tx.commit().map_err(error)?;
        // P1-03: SQLite 事务一旦不可逆提交，立即确认提交本次复制的资源守卫，绝不因后续 DETACH 清理异常误删新库已引用的图片
        asset_guard.commit();
        Ok(())
    })();
    if let Err(detach_err) = conn.execute_batch("DETACH DATABASE imported") {
        if let Ok(fresh) = Storage::open_connection(&root.join("litepaste.db")) {
            *conn = fresh;
        } else if result.is_ok() {
            return Err(error(detach_err));
        }
    }
    result
}
pub const MACHINE_KEYS: &[&str] = &[
    "ocr_backend", "ocr_vision_url", "ocr_vision_model", "ocr_vision_auto", "ocr_rapidocr_exe",
    "ocr_model_dir", "run_as_admin", "wake_hotkey", "settings_hotkey", "pause_hotkey",
    "secret_policy", "excluded_apps", "enable_ocr", "auto_check_update",
    "sc_paste_plain", "sc_copy_only", "sc_preview", "sc_toggle_pin", "sc_toggle_top_pin",
    "sc_edit_note", "sc_ext_action", "sc_delete_item", "sc_undo_delete", "sc_toggle_fav_range",
    "sc_new_group", "sc_focus_search", "sc_pin_window", "sc_open_shortcuts",
    "sc_quick_1", "sc_quick_2", "sc_quick_3", "sc_quick_4", "sc_quick_5",
    "sc_quick_6", "sc_quick_7", "sc_quick_8", "sc_quick_9", "sc_quick_10",
    "sc_category_all", "sc_category_text", "sc_category_image", "sc_category_files",
];

fn retain_local_settings(storage: &Storage, local: &Connection, staged: &Path) -> Result<String, String> {
    let mut next = Storage::open_connection(staged).map_err(error)?;
    let tx = next.transaction().map_err(error)?;
    // 使用本机定义的键类型及唯一约束，避免外部表的排序规则或生成列改变敏感键语义。
    tx.execute_batch("CREATE TABLE local_settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO local_settings SELECT key,value FROM settings;
        DROP TABLE settings; ALTER TABLE local_settings RENAME TO settings;").map_err(error)?;
    // 覆盖恢复生成新实例，不能继承归档中的本机事务锚点。
    tx.execute(
        "DELETE FROM settings WHERE key IN (?1, ?2, ?3, ?4, ?5)",
        params![TRUSTED_DB_ID_KEY, MACHINE_SETTINGS_MAC_KEY,
            crate::secrets::POLICY_DB_INSTANCE_KEY, crate::secrets::POLICY_TX_ANCHOR_KEY, RELOC_TX_ANCHOR_KEY],
    ).map_err(error)?;
    Storage::ensure_db_instance_id(&tx).map_err(error)?;
    let local_anchor = storage.policy_anchor(local);
    let auth_map = if let Some(cfg) = storage.paths.config_dir.as_deref() {
        let policy = crate::secrets::load_authoritative_machine_policy_with_anchor(cfg, &local_anchor)
            .inspect_err(|_| storage.policy_untrusted.store(true, Ordering::Release))?;
        match policy {
            crate::secrets::MachinePolicyLoad::Loaded(auth_map) => Some(auth_map),
            crate::secrets::MachinePolicyLoad::NotInitialized => None,
        }
    } else {
        None
    };
    for key in MACHINE_KEYS {
        let value = if let Some(map) = &auth_map {
            map.get(*key).cloned()
        } else {
            local.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0))
                .optional().map_err(error)?
        };
        tx.execute("DELETE FROM settings WHERE key=?1", [key]).map_err(error)?;
        if let Some(value) = value {
            tx.execute("INSERT INTO settings(key,value) VALUES(?1,?2)", params![key, value]).map_err(error)?;
        }
    }
    tx.commit().map_err(error)?;
    Storage::db_instance_id(&next)
}

enum PureDirCheck {
    Pure,
    NotPure,
    TransientIo,
}

fn is_pure_managed_data_dir(dir: &Path, is_bootstrap: bool) -> bool {
    matches!(
        check_pure_managed_data_dir_for_roots(dir, &[dir], is_bootstrap),
        PureDirCheck::Pure
    )
}

fn check_pure_managed_data_dir_for_roots(dir: &Path, logical_bases: &[&Path], is_bootstrap_root: bool) -> PureDirCheck {
    if !dir.is_dir() {
        return PureDirCheck::NotPure;
    }
    match is_reparse_or_symlink(dir) {
        Ok(true) => return PureDirCheck::NotPure,
        Ok(false) => {}
        Err(_) => return PureDirCheck::TransientIo,
    }
    let db_file = dir.join("litepaste.db");
    let (ref_imgs, ref_icons) = if db_file.exists() {
        if !is_regular_non_reparse_file(&db_file) {
            return PureDirCheck::NotPure;
        }
        let Ok(ro) = Connection::open_with_flags(&db_file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
            return PureDirCheck::TransientIo;
        };
        let Ok(refs) = collect_referenced_managed_names_any(&ro, logical_bases) else {
            return PureDirCheck::TransientIo;
        };
        refs
    } else {
        Default::default()
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return PureDirCheck::TransientIo;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return PureDirCheck::TransientIo;
        };
        let path = entry.path();
        match is_reparse_or_symlink(&path) {
            Ok(true) => return PureDirCheck::NotPure,
            Ok(false) => {}
            Err(_) => return PureDirCheck::TransientIo,
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if path.is_dir() {
            let is_imgs = name == "images";
            if !is_imgs && name != "app_icons" {
                return PureDirCheck::NotPure;
            }
            let Ok(sub_entries) = fs::read_dir(&path) else {
                return PureDirCheck::TransientIo;
            };
            for sub in sub_entries {
                let Ok(sub) = sub else {
                    return PureDirCheck::TransientIo;
                };
                let sp = sub.path();
                if !is_regular_non_reparse_file(&sp) {
                    return PureDirCheck::NotPure;
                }
                let Some(sname) = sub.file_name().to_str().map(str::to_owned) else {
                    return PureDirCheck::NotPure;
                };
                let lower_sname = sname.to_ascii_lowercase();
                let ok_asset = if is_imgs {
                    is_managed_image_filename(&sname) && ref_imgs.contains(&lower_sname)
                } else {
                    is_managed_app_icon_filename(&sname) && ref_icons.contains(&lower_sname)
                };
                if !ok_asset {
                    return PureDirCheck::NotPure;
                }
            }
        } else {
            let allowed_root_file = matches!(
                name.as_str(),
                "litepaste.db"
                    | "litepaste.db-wal"
                    | "litepaste.db-shm"
                    | "litepaste.db-journal"
            ) || allowed_root_aux(&name, is_bootstrap_root);
            if !allowed_root_file {
                return PureDirCheck::NotPure;
            }
        }
    }
    PureDirCheck::Pure
}

// 只回收经本机 DPAPI 授权签发、目录创建时间与数据库 SHA-256 完全匹配、且仅逐文件删除签发时冻结白名单（名称 + 长度 + SHA-256）条目的回滚目录；
// P0-02 & P1-01: 授权标记在整目录交换前即预先写入 `stage.0`（交换完成瞬间自动生效，绝无漏签窗口），删除阶段严禁无过滤重枚举目录，任何后置混入的个人文件一律保留。
const CLEANUP_PENDING: &str = ".litepaste-cleanup-pending";

type CleanupItem = (String, u64, [u8; 32]);
pub const ORPHAN_ASSETS_PENDING: &str = ".litepaste-orphan-assets.dpapi";
const MAX_ORPHANS: usize = 512;

struct OrphanAsset {
    name: String,
    len: u64,
    hash: [u8; 32],
    db_instance_id: String,
}

fn is_managed_orphan_or_image_filename(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("tmp_") else {
        return is_managed_image_filename(name);
    };
    let mut parts = rest.splitn(3, '_');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    parts.next().is_some_and(digits) && parts.next().is_some_and(digits)
        && parts.next().is_some_and(is_managed_image_filename)
}

fn read_orphan_assets(root: &Path) -> Result<Vec<OrphanAsset>, String> {
    let marker = root.join(ORPHAN_ASSETS_PENDING);
    if !may_exist(&marker) {
        return Ok(Vec::new());
    }
    if !is_regular_non_reparse_file(&marker) || fs::metadata(&marker).map_err(error)?.len() > 512 * 1024 {
        return Err("待擦除图片凭证异常".into());
    }
    let plain = crate::secrets::dpapi_open_local_receipt(&fs::read(marker).map_err(error)?)?;
    let doc: serde_json::Value = serde_json::from_slice(&plain).map_err(error)?;
    let invalid = "待擦除图片凭证无效或目录不匹配";
    let items = doc["items"].as_array().ok_or(invalid)?;
    if doc["v"].as_u64() != Some(2) || doc["root"] != normalize_local_key(root) || items.len() > MAX_ORPHANS {
        return Err(invalid.into());
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let name = item["name"].as_str().filter(|n| is_managed_orphan_or_image_filename(n)).ok_or(invalid)?;
        let instance = item["db_instance_id"].as_str().filter(|id| is_hex_len(id, 32)).ok_or(invalid)?;
        let len = item["len"].as_u64().ok_or(invalid)?;
        let hash = unhex::<32>(item["sha256"].as_str().ok_or(invalid)?)?;
        out.push(OrphanAsset { name: name.to_owned(), len, hash, db_instance_id: instance.to_owned() });
    }
    Ok(out)
}

fn write_orphan_assets(root: &Path, items: &[OrphanAsset]) -> Result<(), String> {
    let marker = root.join(ORPHAN_ASSETS_PENDING);
    if items.is_empty() {
        if !is_regular_non_reparse_file(&marker) {
            return Err("待擦除图片凭证已变更".into());
        }
        return fs::remove_file(marker).map_err(error);
    }
    if items.len() > MAX_ORPHANS {
        return Err("待擦除图片队列已满".into());
    }
    let entries: Vec<_> = items.iter().map(|item| {
        serde_json::json!({"name":item.name, "len":item.len, "sha256":hex(&item.hash),
            "db_instance_id":item.db_instance_id})
    }).collect();
    let plain = serde_json::to_vec(&serde_json::json!({
        "v":2, "root":normalize_local_key(root), "items":entries
    })).map_err(error)?;
    let sealed = crate::secrets::dpapi_seal_local_receipt(&plain)?;
    write_exclusive_temp_and_replace(root, ORPHAN_ASSETS_PENDING, &marker, &sealed)
}

fn record_pending_orphan_assets(
    root: &Path, instance: &str, names: &[&str], len: u64, hash: &[u8; 32],
) -> Result<(), String> {
    if !is_hex_len(instance, 32) || !names.iter().all(|n| is_managed_orphan_or_image_filename(n)) {
        return Err("待擦除图片文件名或数据库实例标识不合法".into());
    }
    let mut items = read_orphan_assets(root)?;
    for name in names {
        items.retain(|item| item.db_instance_id != instance || !item.name.eq_ignore_ascii_case(name));
        items.push(OrphanAsset {
            name: (*name).to_owned(), len, hash: *hash, db_instance_id: instance.to_owned(),
        });
    }
    if items.len() > MAX_ORPHANS {
        return Err("待清理孤立图片队列已满，为保护隐私已暂停新图片落盘".into());
    }
    write_orphan_assets(root, &items)
}

pub fn remove_pending_orphan_asset_entries(
    root: &Path, instance: &str, names: &[&str],
) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    let mut items = read_orphan_assets(root)?;
    let before = items.len();
    items.retain(|item| item.db_instance_id != instance
        || !names.iter().any(|n| item.name.eq_ignore_ascii_case(n)));
    if items.len() != before {
        write_orphan_assets(root, &items)?;
    }
    Ok(())
}

fn collect_referenced_image_filenames_in_root(
    conn: &Connection, root: &Path,
) -> Result<std::collections::HashSet<String>, String> {
    use std::path::Component;

    let images = root.join("images");
    let mut referenced = std::collections::HashSet::new();
    let mut stmt = conn.prepare(
        "SELECT kind,image_path,thumb_path,content FROM clips WHERE deleted_at != 1",
    ).map_err(error)?;
    let mut rows = stmt.query([]).map_err(error)?;
    while let Some(row) = rows.next().map_err(error)? {
        let image = row.get_ref(0).map_err(error)?.as_str().map_err(error)?.eq_ignore_ascii_case("image");
        // 普通文本和文件列表中的同名字符串不是图片引用。
        for col in 1..=if image { 3 } else { 2 } {
            let raw = row.get_ref(col).map_err(error)?.as_str().map_err(error)?;
            let path = Path::new(raw);
            if raw.is_empty() || is_unc_like(path) || path.components().any(|c| c == Component::ParentDir) {
                continue;
            }
            let resolved = if path.is_absolute() {
                path.to_owned()
            } else if raw.contains(['/', '\\']) {
                root.join(path)
            } else {
                images.join(path)
            };
            let Some(name) = resolved.file_name().and_then(|n| n.to_str()) else { continue };
            if is_managed_image_filename(name) && resolved.parent().is_some_and(|p| same_local_path(p, &images)) {
                referenced.insert(name.to_ascii_lowercase());
            }
        }
    }
    Ok(referenced)
}

pub fn sweep_pending_orphan_assets(
    conn: &Connection, root: &Path, strict: bool,
) -> Result<(), String> {
    if !may_exist(&root.join(ORPHAN_ASSETS_PENDING)) {
        return Ok(());
    }
    let items = match read_orphan_assets(root) {
        Ok(items) => items,
        Err(_) if !strict => {
            crate::diagnostics::event("storage", "orphan", "marker_busy", 0);
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    let images = root.join("images");
    ensure_dir_not_reparse(&images, "图片缓存目录")?;
    // 防止复核引用后插入新记录，软删除记录也参与保护。
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
        .map_err(error)?;
    let current = Storage::db_instance_id(&tx).ok();
    if current.is_none() || items.iter().any(|item| Some(&item.db_instance_id) != current.as_ref()) {
        return if strict {
            Err("存在归属未确认数据库实例的待清理图片凭证，为保护隔离备份原图已中止操作".into())
        } else {
            Ok(())
        };
    }
    let referenced = collect_referenced_image_filenames_in_root(&tx, root)?;
    let mut remaining = Vec::new();
    for item in items {
        if !referenced.contains(&item.name.to_ascii_lowercase())
            && matches!(remove_verified_file_atomic(&images.join(&item.name), item.len, &item.hash),
                RemoveFileOutcome::TransientBusy)
        {
            remaining.push(item);
        }
    }
    tx.commit().map_err(error)?;
    if let Err(e) = write_orphan_assets(root, &remaining) {
        if strict {
            return Err(e);
        }
        crate::diagnostics::event("storage", "orphan", "marker_busy", 0);
        return Ok(());
    }
    if strict && !remaining.is_empty() {
        return Err("存在尚被外部程序占用的待擦除未入库图片缓存，请稍后重试".into());
    }
    Ok(())
}

fn allowed_root_aux(name: &str, bootstrap: bool) -> bool {
    matches!(name, ".litepaste-managed-root" | CLEANUP_PENDING | ORPHAN_ASSETS_PENDING)
        || (bootstrap && matches!(name, DATA_ROOT_POINTER_FILE | DATA_ROOT_PENDING_FILE | DATA_ROOT_VOLUME_FILE))
}

struct VerifiedCleanupReceipt {
    installed_db_instance_id: String,
    expected_ctime: u64,
    expected_db_len: u64,
    expected_db_hash: [u8; 32],
    root_aux: Vec<CleanupItem>,
    images: Vec<CleanupItem>,
    app_icons: Vec<CleanupItem>,
}

fn build_sealed_cleanup_receipt(
    source_dir: &Path,
    logical_root: &Path,
    expected_prev: &Path,
    installed_db_instance_id: &str,
    is_bootstrap_root: bool,
) -> Result<Vec<u8>, String> {
    use std::os::windows::fs::MetadataExt;
    if installed_db_instance_id.is_empty() {
        return Err("无法为缺少实例标识的新库签发清理凭证".into());
    }
    if !source_dir.is_dir() || is_reparse_or_symlink(source_dir)? {
        return Err("待签发清理凭证的目录状态异常".into());
    }
    let dir_ctime = fs::symlink_metadata(source_dir)
        .map_err(error)?
        .creation_time();
    if dir_ctime == 0 {
        return Err("无法读取目录创建时间".into());
    }
    let mut root_aux = Vec::new();
    let mut db = None;
    for entry in fs::read_dir(source_dir).map_err(error)? {
        let entry = entry.map_err(error)?;
        let name = entry.file_name().into_string().map_err(|_| "回滚目录含非 UTF-8 文件名")?;
        let path = entry.path();
        match name.as_str() {
            "images" | "app_icons" if entry.file_type().map_err(error)?.is_dir() => {
                ensure_dir_not_reparse(&path, "回滚资源子目录")?;
            }
            "litepaste.db" => db = Some(sha256_file(&path)?),
            _ if allowed_root_aux(&name, is_bootstrap_root) => {
                let (len, hash) = sha256_file(&path)?;
                root_aux.push(serde_json::json!({
                    "name": name, "len": len, "sha256": hex(&hash),
                }));
            }
            _ => return Err(format!("回滚根目录含未授权条目 ({name})")),
        }
    }
    let (db_len, db_hash) = db.ok_or("回滚根目录缺少主库")?;

    let collect_sub = |sub: &str, is_images: bool| -> Result<Vec<serde_json::Value>, String> {
        let mut list = Vec::new();
        let sub_dir = source_dir.join(sub);
        if !sub_dir.exists() {
            return Ok(list);
        }
        ensure_dir_not_reparse(&sub_dir, "回滚资源子目录")?;
        for entry in fs::read_dir(&sub_dir).map_err(error)? {
            let entry = entry.map_err(error)?;
            let p = entry.path();
            let Some(fname) = entry.file_name().to_str().map(str::to_owned) else {
                return Err("回滚目录含非 UTF-8 文件名".into());
            };
            let valid = if is_images {
                is_managed_image_filename(&fname)
            } else {
                is_managed_app_icon_filename(&fname)
            };
            if !valid {
                return Err(format!("回滚目录含非受管文件 ({fname})"));
            }
            let (flen, fhash) = sha256_file(&p)?;
            list.push(serde_json::json!({
                "name": fname,
                "len": flen,
                "sha256": hex(&fhash),
            }));
        }
        Ok(list)
    };
    let images = collect_sub("images", true)?;
    let app_icons = collect_sub("app_icons", false)?;
    let receipt = serde_json::to_vec(&serde_json::json!({
        "v": 4u64,
        "installed_db_instance_id": installed_db_instance_id,
        "root": normalize_local_key(logical_root),
        "prev": normalize_local_key(expected_prev),
        "ctime": dir_ctime,
        "db_len": db_len,
        "db_sha256": hex(&db_hash),
        "root_aux": root_aux,
        "images": images,
        "app_icons": app_icons,
    }))
    .map_err(error)?;
    crate::secrets::dpapi_seal_local_receipt(&receipt)
}

#[cfg(test)]
fn issue_cleanup_marker(root: &Path, previous: &Path) -> Result<(), String> {
    let conn = Connection::open(root.join("litepaste.db")).map_err(error)?;
    conn.execute_batch("CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);")
        .map_err(error)?;
    Storage::ensure_db_instance_id(&conn).map_err(error)?;
    let installed = Storage::db_instance_id(&conn)?;
    let sealed = build_sealed_cleanup_receipt(previous, root, previous, &installed, false)?;
    let marker = root.join(CLEANUP_PENDING);
    write_exclusive_temp_and_replace(root, CLEANUP_PENDING, &marker, &sealed)
}

fn parse_cleanup_receipt(
    cipher: &[u8],
    root: &Path,
    previous: &Path,
    bootstrap: bool,
) -> Option<VerifiedCleanupReceipt> {
    let plain = crate::secrets::dpapi_open_local_receipt(cipher).ok()?;
    let val: serde_json::Value = serde_json::from_slice(&plain).ok()?;
    if val.get("v")?.as_u64()? != 4 {
        return None;
    }
    if val.get("root")?.as_str()? != normalize_local_key(root)
        || val.get("prev")?.as_str()? != normalize_local_key(previous)
    {
        return None;
    }
    let expected_ctime = val.get("ctime")?.as_u64().filter(|&c| c > 0)?;
    let expected_db_len = val.get("db_len")?.as_u64()?;
    let expected_db_hash = unhex::<32>(val.get("db_sha256")?.as_str()?).ok()?;
    let parse_items = |key: &str| -> Option<Vec<CleanupItem>> {
        let arr = val.get(key)?.as_array()?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let name = item.get("name")?.as_str()?.to_owned();
            if name.contains(['/', '\\', ':', '\0']) {
                return None;
            }
            let valid = match key {
                "images" => is_managed_image_filename(&name),
                "app_icons" => is_managed_app_icon_filename(&name),
                "root_aux" => allowed_root_aux(&name, bootstrap),
                _ => false,
            };
            if !valid {
                return None;
            }
            let len = item.get("len")?.as_u64()?;
            let hash = unhex::<32>(item.get("sha256")?.as_str()?).ok()?;
            out.push((name, len, hash));
        }
        Some(out)
    };
    Some(VerifiedCleanupReceipt {
        installed_db_instance_id: val.get("installed_db_instance_id")?.as_str().filter(|s| !s.is_empty())?.to_owned(),
        expected_ctime,
        expected_db_len,
        expected_db_hash,
        root_aux: parse_items("root_aux")?,
        images: parse_items("images")?,
        app_icons: parse_items("app_icons")?,
    })
}

enum RemoveOutcome {
    Done,
    TransientBusy,
    ForeignTainted,
}

fn check_cleanup_root(previous: &Path, receipt: Option<&VerifiedCleanupReceipt>) -> RemoveOutcome {
    let Ok(entries) = fs::read_dir(previous) else {
        return RemoveOutcome::TransientBusy;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return RemoveOutcome::TransientBusy;
        };
        let Ok(name) = entry.file_name().into_string() else {
            return RemoveOutcome::ForeignTainted;
        };
        if name == "litepaste.db" {
            continue;
        }
        if let Some(receipt) = receipt {
            if matches!(name.as_str(), "images" | "app_icons")
                || receipt.root_aux.iter().any(|(n, _, _)| n == &name)
            {
                continue;
            }
        }
        return RemoveOutcome::ForeignTainted;
    }
    RemoveOutcome::Done
}

fn remove_cleanup_items(dir: &Path, items: &[CleanupItem]) -> RemoveOutcome {
    for (name, len, hash) in items {
        match remove_verified_file_atomic(&dir.join(name), *len, hash) {
            RemoveFileOutcome::Deleted | RemoveFileOutcome::NotFound => {}
            RemoveFileOutcome::TransientBusy => return RemoveOutcome::TransientBusy,
            RemoveFileOutcome::ForeignMismatch => return RemoveOutcome::ForeignTainted,
        }
    }
    RemoveOutcome::Done
}

fn remove_allowlisted_previous_dir_db_last(
    previous: &Path,
    receipt: &VerifiedCleanupReceipt,
) -> RemoveOutcome {
    match check_cleanup_root(previous, Some(receipt)) {
        RemoveOutcome::Done => {}
        other => return other,
    }
    for (sub, items) in [
        ("images", &receipt.images),
        ("app_icons", &receipt.app_icons),
    ] {
        let sub_dir = previous.join(sub);
        match fs::symlink_metadata(&sub_dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return RemoveOutcome::TransientBusy,
            Ok(meta) if !meta.is_dir() || is_reparse_or_symlink(&sub_dir).unwrap_or(true) => {
                return RemoveOutcome::ForeignTainted;
            }
            Ok(_) => {}
        }
        match remove_cleanup_items(&sub_dir, items) {
            RemoveOutcome::Done => {}
            other => return other,
        }
        let Ok(mut remaining) = fs::read_dir(&sub_dir) else {
            return RemoveOutcome::TransientBusy;
        };
        if remaining.next().is_some() {
            return RemoveOutcome::ForeignTainted;
        }
        drop(remaining);
        if fs::remove_dir(&sub_dir).is_err() && sub_dir.exists() {
            return RemoveOutcome::TransientBusy;
        }
    }
    match remove_cleanup_items(previous, &receipt.root_aux) {
        RemoveOutcome::Done => {}
        other => return other,
    }
    // 最后再枚举一次，任何新文件都使删除主库的授权失效。
    match check_cleanup_root(previous, None) {
        RemoveOutcome::Done => {}
        other => return other,
    }
    let db = previous.join("litepaste.db");
    match remove_verified_file_atomic(&db, receipt.expected_db_len, &receipt.expected_db_hash) {
        RemoveFileOutcome::Deleted | RemoveFileOutcome::NotFound => {}
        RemoveFileOutcome::TransientBusy => return RemoveOutcome::TransientBusy,
        RemoveFileOutcome::ForeignMismatch => return RemoveOutcome::ForeignTainted,
    }
    if fs::remove_dir(previous).is_ok() || !previous.exists() {
        RemoveOutcome::Done
    } else {
        RemoveOutcome::TransientBusy
    }
}

fn sqlite_write_version(db: &Path) -> Option<u8> {
    if !is_regular_non_reparse_file(db) {
        return None;
    }
    let mut header = [0u8; 19];
    File::open(db).ok()?.read_exact(&mut header).ok()?;
    (&header[..16] == b"SQLite format 3\0").then_some(header[18])
}

fn active_db_is_healthy_and_matches_receipt(
    root: &Path,
    expected_instance_id: &str,
    already_open_conn: Option<&Connection>,
) -> bool {
    let db = root.join("litepaste.db");
    let opened;
    let conn = if let Some(conn) = already_open_conn {
        if !conn.path().is_some_and(|p| same_local_path(Path::new(p), &db)) {
            return false;
        }
        conn
    } else {
        if sqlite_write_version(&db).is_none() {
            return false;
        }
        let Ok(ro) = Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
            return false;
        };
        opened = ro;
        &opened
    };
    conn.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))
        .is_ok_and(|check| check == "ok")
        && Storage::db_instance_id(conn).is_ok_and(|id| id == expected_instance_id)
}

pub fn retry_cleanup(root: &Path, is_bootstrap: bool) {
    retry_cleanup_inner(root, None, false, is_bootstrap);
}

pub fn retry_cleanup_with_conn(root: &Path, already_open_conn: Option<&Connection>, is_bootstrap: bool) {
    // 启动和换库期间只在回滚目录已清空后撤销凭证。
    retry_cleanup_inner(root, already_open_conn, true, is_bootstrap);
}

fn retry_cleanup_inner(root: &Path, already_open_conn: Option<&Connection>, preserve_pending: bool, is_bootstrap: bool) {
    use std::os::windows::fs::MetadataExt;
    let marker = root.join(CLEANUP_PENDING);
    if !marker.exists() && fs::symlink_metadata(&marker).is_err() {
        return;
    }
    if is_reparse_or_symlink(&marker).unwrap_or(true) || !marker.is_file() {
        return;
    }
    if !is_regular_non_reparse_file(&root.join("litepaste.db")) {
        return;
    }
    let previous = crate::storage::previous_dir(root);
    let clear_marker = || {
        if !preserve_pending || !may_exist(&previous) {
            let _ = fs::remove_file(&marker);
        }
    };
    let cipher = match fs::read(&marker) {
        Ok(b) if !b.is_empty() => b,
        Ok(_) => {
            clear_marker();
            return;
        }
        Err(_) => {
            crate::diagnostics::event("backup", "cleanup", "busy", 0);
            return;
        }
    };
    let Some(receipt) = parse_cleanup_receipt(&cipher, root, &previous, is_bootstrap) else {
        clear_marker();
        return;
    };
    // 必须先证明替换库仍健康且身份一致，损坏或隔离重建时保留原库和凭证。
    if !active_db_is_healthy_and_matches_receipt(root, &receipt.installed_db_instance_id, already_open_conn) {
        return;
    }
    if is_reparse_or_symlink(&previous).unwrap_or(true) {
        return;
    }
    if !may_exist(&previous) {
        clear_marker();
        return;
    }
    let Ok(prev_meta) = fs::symlink_metadata(&previous) else {
        crate::diagnostics::event("backup", "cleanup", "busy", 0);
        return;
    };
    if prev_meta.creation_time() != receipt.expected_ctime {
        clear_marker();
        return;
    }
    let prev_db = previous.join("litepaste.db");
    if !may_exist(&prev_db) {
        let is_empty = fs::read_dir(&previous)
            .ok()
            .is_some_and(|mut it| it.next().is_none());
        if is_empty {
            if fs::remove_dir(&previous).is_ok() || !previous.exists() {
                clear_marker();
            } else {
                crate::diagnostics::event("backup", "cleanup", "busy", 0);
            }
        } else {
            clear_marker();
        }
        return;
    }
    if !is_regular_non_reparse_file(&prev_db) {
        clear_marker();
        return;
    }
    match sha256_file(&prev_db) {
        Ok((actual_len, actual_hash)) => {
            if actual_len != receipt.expected_db_len || actual_hash != receipt.expected_db_hash {
                clear_marker();
                return;
            }
        }
        Err(_) => {
            crate::diagnostics::event("backup", "cleanup", "busy", 0);
            return;
        }
    }
    // SQLite 即使只读打开也会探测旁路日志，先排除签发后混入的文件。
    match check_cleanup_root(&previous, Some(&receipt)) {
        RemoveOutcome::Done => {}
        RemoveOutcome::ForeignTainted => {
            clear_marker();
            return;
        }
        RemoveOutcome::TransientBusy => return,
    }
    match check_pure_managed_data_dir_for_roots(&previous, &[&previous, root], is_bootstrap) {
        PureDirCheck::Pure => {}
        PureDirCheck::NotPure => {
            clear_marker();
            return;
        }
        PureDirCheck::TransientIo => {
            crate::diagnostics::event("backup", "cleanup", "busy", 0);
            return;
        }
    }
    match remove_allowlisted_previous_dir_db_last(&previous, &receipt) {
        RemoveOutcome::Done | RemoveOutcome::ForeignTainted => {
            clear_marker();
        }
        RemoveOutcome::TransientBusy => {
            crate::diagnostics::event("backup", "cleanup", "busy", 0);
        }
    }
}

fn overwrite(storage:&Storage,unpacked:&Path)->Result<(),String> {
    let root=storage.data_dir();
    // 必须在旧实例仍在线时完成清扫，混合目录也不能遗留跨实例凭证。
    {
        let conn = storage.conn.lock().map_err(error)?;
        sweep_pending_orphan_assets(&conn, &root, true)?;
        sweep_tombstones_under_lock(&conn, &root, true)?;
    }
    let is_bootstrap = !storage.is_custom_data_dir();
    if !is_pure_managed_data_dir(&root, is_bootstrap) {
        // P0-05 & P0-06: 含个人文件、未引用资源或历史恢复备份的目录执行原地受管替换，并复用 RelocateRollbackGuard 保全回滚材料
        let mut rollback = RelocateRollbackGuard::new(&root, true);
        let stage = TempDir::new(&root)?;
        let stage_dir = stage.0.clone();
        rollback.stage = Some(stage);
        let staged_db = stage_dir.join("litepaste.db");
        fs::copy(unpacked.join("litepaste.db"), &staged_db).map_err(error)?;
        let mut conn = storage.conn.lock().map_err(error)?;
        retain_local_settings(storage, &conn, &staged_db)?;
        for dir in ["images", "app_icons"] {
            copy_verified_archive_tree(
                &unpacked.join(dir),
                &root.join(dir),
                dir == "images",
                Some(&mut rollback),
                None,
            )?;
        }
        let (placed_len, placed_hash) = sha256_file(&staged_db)?;
        let prev_db = stage_dir.join("prev.db");
        checkpoint_for_relocation(&conn)?;
        let target_db = root.join("litepaste.db");
        if has_db_sidecars(&target_db) {
            return Err("目标数据库仍存在未归并的附属日志，已中止覆盖恢复".into());
        }
        fs::copy(&target_db, &prev_db).map_err(error)?;
        let empty = Connection::open_in_memory().map_err(error)?;
        drop(std::mem::replace(&mut *conn, empty));
        if has_db_sidecars(&target_db) {
            return match Storage::open_connection(&target_db) {
                Ok(reopened) => {
                    *conn = reopened;
                    Err("目标数据库出现并发附属日志，已中止覆盖恢复".into())
                }
                Err(reopen_err) => Err(format!("覆盖恢复中止且重新打开原库失败，请立即重启应用：{reopen_err}")),
            };
        }
        if let Err(e) = replace_file(&staged_db, &target_db) {
            return match Storage::open_connection(&target_db) {
                Ok(reopened) => {
                    *conn = reopened;
                    Err(e)
                }
                Err(reopen_err) => Err(format!("{e}（重新打开原库失败，请立即重启应用：{reopen_err}）")),
            };
        }
        rollback.prev_target_backup = Some((prev_db, target_db.clone(), placed_len, placed_hash));
        match Storage::open_connection(&target_db).map_err(error) {
            Ok(next) => {
                *conn = next;
                rollback.commit();
                storage.generation.fetch_add(1, Ordering::AcqRel);
                return Ok(());
            }
            Err(reason) => {
                let full_err = rollback.rollback_now(reason);
                return match Storage::open_connection(&target_db) {
                    Ok(reopened) => {
                        *conn = reopened;
                        Err(full_err)
                    }
                    Err(reopen_err) => Err(format!("{full_err}（重新打开数据库失败，请立即重启应用：{reopen_err}）")),
                };
            }
        }
    }
    let parent=root.parent().ok_or("数据目录无父目录")?;let stage=TempDir::new(parent)?;
    fs::copy(unpacked.join("litepaste.db"),stage.0.join("litepaste.db")).map_err(error)?;
    for dir in ["images","app_icons"]{
        copy_verified_archive_tree(&unpacked.join(dir), &stage.0.join(dir), dir == "images", None, None)?;
    }
    let previous = crate::storage::previous_dir(&root);
    retry_cleanup(&root, is_bootstrap);
    if previous.exists(){return Err("已有 .bak_prev 回滚目录，请先检查它".into());}
    let mut conn=storage.conn.lock().map_err(error)?;
    let installed_db_instance_id = retain_local_settings(storage, &conn, &stage.0.join("litepaste.db"))?;
    ensure_managed_root_marker(&stage.0)?;
    checkpoint_for_relocation(&conn)?;
    let empty=Connection::open_in_memory().map_err(error)?;
    drop(std::mem::replace(&mut *conn,empty));
    // P1-01: 在整目录交换之前预先为当前已关闭的纯受管目录签发 DPAPI 白名单清理凭证并写入 `stage.0`，若签发失败直接重新打开原库返回错误，绝不产生无标记 `.bak_prev`
    let pre_sealed_cleanup = match build_sealed_cleanup_receipt(&root, &root, &previous, &installed_db_instance_id, is_bootstrap).and_then(|sealed| {
        let stage_marker = stage.0.join(CLEANUP_PENDING);
        write_exclusive_temp_and_replace(&stage.0, CLEANUP_PENDING, &stage_marker, &sealed)
    }) {
        Ok(()) => Ok(()),
        Err(e) => {
            *conn = Storage::open_connection(&root.join("litepaste.db"))
                .map_err(|reopen_err| format!("{e}（重新打开原库失败，请立即重启应用：{reopen_err}）"))?;
            Err(e)
        }
    };
    pre_sealed_cleanup?;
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
            *conn = Storage::open_connection(&root.join("litepaste.db"))
                .map_err(|reopen_err| format!("{reason}（重新打开原库失败，请立即重启应用：{reopen_err}）"))?;
            return Err(reason);
        }
    }
    #[cfg(test)]
    tests::AFTER_OVERWRITE_SWAP.with(|hook| {
        if let Some(run) = hook.take() {
            run(&previous);
        }
    });
    retry_cleanup_with_conn(&root, Some(&conn), is_bootstrap);
    Ok(())
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelocateKind {
    Unchanged,
    Loaded,
    Initialized,
    Migrated,
    MergedExisting,
    CreatedSubfolder { merged: bool },
    ResetToDefault { merged: bool },
}

#[derive(Debug, Clone)]
pub struct RelocateReport {
    pub path: PathBuf,
    pub kind: RelocateKind,
    pub cleanup_incomplete: bool,
    pub rich_conflict_preserved: bool,
}

/// 严格校验并独占创建 `.litepaste-managed-root` 标记：
/// - 若已存在符号链接、重解析点或非常规文件（如目录/设备），立即返回错误拒绝访问，绝不跟随链接覆盖个人文件；
/// - 若已是普通非重解析文件则保持不动；仅在不存在时以 `create_new(true)` 独占创建。
fn local_path_under_dir(path: &Path, dir: &Path) -> bool {
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    crate::clipboard::path_under_dir(path, dir)
        || crate::clipboard::path_under_dir(
            &PathBuf::from(normalize_local_key(path)),
            &PathBuf::from(normalize_local_key(dir)),
        )
}

pub fn ensure_managed_root_marker(dir: &Path) -> Result<(), String> {
    use std::io::Write;
    use std::os::windows::fs::MetadataExt;
    if local_path_under_dir(dir, &std::env::temp_dir()) {
        return Ok(());
    }
    ensure_dir_not_reparse(dir, "数据目录")?;
    let marker = dir.join(".litepaste-managed-root");
    match fs::symlink_metadata(&marker) {
        Ok(meta) => {
            if !meta.is_file()
                || meta.file_type().is_symlink()
                || (meta.file_attributes() & ATTR_REPARSE_POINT) != 0
            {
                return Err("数据目录中的 .litepaste-managed-root 为符号链接或异常对象，已拒绝访问以保护本地文件".into());
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&marker)
                .map_err(error)?;
            f.write_all(b"LitePaste\n").map_err(error)?;
            f.sync_all().map_err(error)
        }
        Err(e) => Err(error(e)),
    }
}

fn managed_asset_target(sub_dir: &Path, filename: &str, is_images: bool) -> Result<PathBuf, String> {
    if filename.contains(['/', '\\', ':', '\0']) {
        return Err("受管资源文件名包含非法路径分隔符".into());
    }
    let valid_name = if is_images {
        is_managed_image_filename(filename)
    } else {
        is_managed_app_icon_filename(filename)
    };
    if !valid_name {
        return Err(format!("拒绝写入非受管命名的资源文件 ({filename})"));
    }
    if sub_dir.exists() {
        ensure_dir_not_reparse(sub_dir, "受管资源子目录")?;
    } else {
        fs::create_dir_all(sub_dir).map_err(error)?;
        ensure_dir_not_reparse(sub_dir, "受管资源子目录")?;
    }
    Ok(sub_dir.join(filename))
}

// 先让内核负责异常退出时的删除，完整写入并刷盘后才交给持久化凭证。
fn write_tracked_image_stage(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, CREATE_NEW, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE,
    };

    let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()), GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0,
            FILE_SHARE_NONE, None, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, HANDLE::default(),
        )
    }.map_err(error)?;
    let mut file = unsafe { File::from_raw_handle(handle.0) };
    set_delete_disposition(&file, true).map_err(error)?;
    file.write_all(bytes).map_err(error)?;
    file.sync_all().map_err(error)?;
    set_delete_disposition(&file, false).map_err(error)
}

// 复用已有图片无须预写，新增图片须在同一份凭证中登记暂存名和正式名。
pub fn write_bytes_atomic_non_reparse(
    root: &Path,
    instance: &str,
    filename: &str,
    bytes: &[u8],
    hash: &[u8; 32],
    equivalent: impl FnOnce(&Path) -> bool,
) -> Result<(PathBuf, Option<String>), String> {
    let dir = root.join("images");
    let target = managed_asset_target(&dir, filename, true)?;
    let len = bytes.len() as u64;
    if !may_exist(&target) {
        let stage_name = format!("tmp_{}_{}_{filename}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let temp = dir.join(&stage_name);
        let names = [stage_name.as_str(), filename];
        if may_exist(&temp) {
            return Err("图片暂存文件已存在，已中止写入".into());
        }
        record_pending_orphan_assets(root, instance, &names, len, hash)?;
        write_tracked_image_stage(&temp, bytes)?;
        if move_file_no_overwrite(&temp, &target).is_ok() {
            return Ok((target, Some(stage_name)));
        }
        let busy = matches!(remove_verified_file_atomic(&temp, len, hash), RemoveFileOutcome::TransientBusy);
        let _ = remove_pending_orphan_asset_entries(root, instance, if busy { &names[1..] } else { &names });
    }
    if open_verified_readonly_pin(&target, len, hash).is_none() {
        let _pin = pin_regular_file(&target).ok_or("无法锁定已有图片文件")?;
        if !equivalent(&target) {
            return Err(format!("无法安全写入或复用图片文件 ({filename})"));
        }
    }
    Ok((target, None))
}

pub fn write_managed_asset_bytes(
    sub_dir: &Path,
    filename: &str,
    is_images: bool,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    let target = managed_asset_target(sub_dir, filename, is_images)?;
    write_exclusive_temp_and_replace(sub_dir, filename, &target, bytes)?;
    Ok(target)
}

pub fn encode_png_to_managed_asset(
    sub_dir: &Path,
    filename: &str,
    is_images: bool,
    img: &image::DynamicImage,
) -> Result<PathBuf, String> {
    write_managed_asset_bytes(sub_dir, filename, is_images, &encode_png_bytes(img)?)
}

pub fn encode_png_bytes(img: &image::DynamicImage) -> Result<Vec<u8>, String> {
    let mut png_bytes = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .map_err(error)?;
    Ok(png_bytes)
}

fn try_strip_against_one_base(full_clean: &str, base: &Path) -> Option<PathBuf> {
    let base_raw = base.to_string_lossy().replace('/', "\\");
    let base_clean = base_raw
        .strip_prefix(r"\\?\")
        .unwrap_or(&base_raw)
        .trim_end_matches('\\');
    if base_clean.is_empty()
        || full_clean.len() <= base_clean.len()
        || !full_clean
            .get(..base_clean.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(base_clean))
        || full_clean.as_bytes().get(base_clean.len()) != Some(&b'\\')
    {
        return None;
    }
    let rel = &full_clean[base_clean.len() + 1..];
    let (raw_dir, file) = rel.split_once('\\')?;
    let canonical_folder = if raw_dir.eq_ignore_ascii_case("images") {
        "images"
    } else if raw_dir.eq_ignore_ascii_case("app_icons") {
        "app_icons"
    } else {
        return None;
    };
    let candidate = format!("{canonical_folder}/{file}");
    if resource_path(&candidate, canonical_folder) {
        Some(PathBuf::from(canonical_folder).join(file))
    } else {
        None
    }
}

fn strip_local_managed_prefix(full: &str, base: &Path) -> Option<PathBuf> {
    if full.is_empty() || is_unc_like(Path::new(full)) || is_unc_like(base) {
        return None;
    }
    let full_raw = full.replace('/', "\\");
    if !Path::new(&full_raw).is_absolute() && !full_raw.starts_with('\\') {
        if let Some((raw_dir, file)) = full_raw.split_once('\\') {
            let canonical_folder = if raw_dir.eq_ignore_ascii_case("images") {
                Some("images")
            } else if raw_dir.eq_ignore_ascii_case("app_icons") {
                Some("app_icons")
            } else {
                None
            };
            if let Some(folder) = canonical_folder {
                let candidate = format!("{folder}/{file}");
                if resource_path(&candidate, folder) {
                    return Some(PathBuf::from(folder).join(file));
                }
            }
        }
    }
    let full_clean = full_raw.strip_prefix(r"\\?\").unwrap_or(&full_raw);
    if Path::new(full_clean)
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    try_strip_against_one_base(full_clean, base).or_else(|| {
        let full_resolved = canonicalize_with_missing_tail(Path::new(full_clean));
        let full_res_str = full_resolved.to_string_lossy().replace('/', "\\");
        let full_res_clean = full_res_str.strip_prefix(r"\\?\").unwrap_or(&full_res_str);
        let base_resolved = canonicalize_with_missing_tail(base);
        try_strip_against_one_base(full_res_clean, &base_resolved)
    })
}

pub fn is_trusted_ecopaste_asset_path(
    file_path: &Path,
    config_dir: Option<&Path>,
    is_images: bool,
) -> bool {
    use std::path::Component;
    if is_unc_like(file_path)
        || file_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    if !crate::clipboard::is_image_file_path(&file_path.to_string_lossy())
        || !is_regular_non_reparse_file(file_path)
    {
        return false;
    }
    let mut cur = file_path.parent();
    while let Some(d) = cur {
        if !is_drive_root(d) && is_reparse_or_symlink(d).unwrap_or(true) {
            return false;
        }
        cur = d.parent();
    }
    let Ok(canon) = file_path.canonicalize() else {
        return false;
    };
    let trusted_roots = Storage::known_local_ecopaste_roots(config_dir);
    matches_ecopaste_asset(&canon, &trusted_roots, is_images)
}

fn matches_ecopaste_asset(canon: &Path, trusted_roots: &[PathBuf], is_images: bool) -> bool {
    use std::path::Component;
    for eco_root in trusted_roots {
        let Ok(rel) = canon.strip_prefix(eco_root) else {
            continue;
        };
        let parts: Vec<String> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(os) => os.to_str().map(|s| s.to_ascii_lowercase()),
                _ => None,
            })
            .collect();
        if is_images {
            // 新版 EcoPaste: <eco_root>/resources/clipboard-images/origin/<shard>/<file>
            let modern_match = parts.len() == 5
                && parts[0] == "resources"
                && parts[1] == "clipboard-images"
                && parts[2] == "origin"
                && !parts[3].is_empty()
                && !parts[4].is_empty();
            // 旧版 EcoPaste: <eco_root>/images/<file>
            let legacy_match = parts.len() == 2 && parts[0] == "images" && !parts[1].is_empty();
            if modern_match || legacy_match {
                return true;
            }
        } else {
            // 新版 EcoPaste 应用图标: <eco_root>/resources/app-icons/<file>
            if parts.len() == 3
                && parts[0] == "resources"
                && parts[1] == "app-icons"
                && !parts[2].is_empty()
            {
                return true;
            }
        }
    }
    false
}

const TRUSTED_DB_ID_KEY: &str = "machine_db_id";
const MACHINE_SETTINGS_MAC_KEY: &str = "machine_settings_mac";

pub fn extract_machine_policy_from_conn(
    conn: &Connection,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let mut map = std::collections::BTreeMap::new();
    for key in MACHINE_KEYS {
        let val: Option<String> = conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
            .optional()
            .map_err(error)?;
        if let Some(v) = val {
            map.insert((*key).to_owned(), v);
        }
    }
    Ok(map)
}

pub fn write_machine_policy_to_conn(
    conn: &Connection,
    policy: &std::collections::BTreeMap<String, String>,
    guard: Option<&crate::secrets::MachinePolicyGuard>,
) -> Result<(), String> {
    conn.execute_batch("SAVEPOINT apply_machine_policy")
        .map_err(error)?;
    let res = (|| -> Result<(), String> {
        conn.execute(
            "DELETE FROM settings WHERE key IN (?1, ?2)",
            params![TRUSTED_DB_ID_KEY, MACHINE_SETTINGS_MAC_KEY],
        )
        .map_err(error)?;
        for key in MACHINE_KEYS {
            conn.execute("DELETE FROM settings WHERE key = ?1", [key])
                .map_err(error)?;
            if let Some(val) = policy.get(*key) {
                conn.execute(
                    "INSERT INTO settings(key, value) VALUES(?1, ?2)",
                    params![key, val],
                )
                .map_err(error)?;
            }
        }
        if let Some(guard) = guard {
            Storage::write_policy_anchor(conn, guard)?;
        }
        Ok(())
    })();
    match res {
        Ok(()) => conn
            .execute_batch("RELEASE SAVEPOINT apply_machine_policy")
            .map_err(error),
        Err(e) => {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT apply_machine_policy; RELEASE SAVEPOINT apply_machine_policy;",
            );
            Err(e)
        }
    }
}

/// 针对首次升级的旧版 (v1.0.0) 自定义目录策略映射表执行无损隐私升级：
/// 完整保留 `excluded_apps`、隐私策略（旧版 mask 与 off 合并）与全部快捷键，仅隔离未经验证的外部可执行程序与自动提权项。
fn sanitize_legacy_custom_policy_map(
    conn_for_backup: Option<&Connection>,
    map: &mut std::collections::BTreeMap<String, String>,
) -> Option<String> {
    if map.get("secret_policy").map(String::as_str) == Some("mask") {
        map.insert("secret_policy".into(), "off".into());
    }
    if map.get("ocr_vision_auto").map(String::as_str) == Some("1") {
        map.insert("ocr_vision_auto".into(), "0".into());
    }
    let had_exec = map.get("run_as_admin").is_some_and(|v| v == "1")
        || map
            .get("ocr_rapidocr_exe")
            .is_some_and(|v| !v.trim().is_empty())
        || map
            .get("ocr_model_dir")
            .is_some_and(|v| !v.trim().is_empty());
    if had_exec {
        if let Some(conn) = conn_for_backup {
            let backup_json = serde_json::json!({
                "run_as_admin": map.get("run_as_admin"),
                "ocr_rapidocr_exe": map.get("ocr_rapidocr_exe"),
                "ocr_model_dir": map.get("ocr_model_dir"),
            })
            .to_string();
            let _ = conn.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES('legacy_custom_exec_backup', ?1)",
                [backup_json],
            );
        }
        map.insert("run_as_admin".into(), "0".into());
        map.insert("ocr_rapidocr_exe".into(), String::new());
        map.insert("ocr_model_dir".into(), String::new());
        return Some(
            "已安全升级自定义数据目录隐私策略；出于安全考虑请重新确认外部 OCR 引擎或管理员启动项"
                .into(),
        );
    }
    None
}

/// 启动时对本机权威 DPAPI 机器策略与当前数据库执行一致性对齐：
/// - 若 `machine_policy.dpapi` 已存在：强制以该权威策略为准覆盖数据库 `MACHINE_KEYS`（离线删改数据库无任何作用）；
/// - 若 `machine_policy.dpapi` 尚未初始化（v1.0.0 首次升级）：默认目录无损迁入；自定义外部目录完整保留 `excluded_apps`、隐私遮罩策略与热键，仅隔离未认证的外部可执行程序与自动提权项；
/// - 若 `machine_policy.dpapi` 读取或解密失败：返回 `(true, Some(warn))` 进入失败闭锁保护态，禁止加载高权限执行项。
pub fn reconcile_startup_machine_policy(
    conn: &Connection,
    config_dir: &Path,
    is_custom_dir: bool,
) -> (bool, Option<String>) {
    let anchor = Storage::read_policy_anchor_from_conn(conn);
    match crate::secrets::load_authoritative_machine_policy_with_anchor(config_dir, &anchor) {
        Ok(crate::secrets::MachinePolicyLoad::Loaded(auth_map)) => {
            if let Err(e) = write_machine_policy_to_conn(conn, &auth_map, None) {
                return (
                    false,
                    Some(format!("同步本机权威安全配置至数据库失败（{e}），当前以本机安全配置为准")),
                );
            }
            (false, None)
        }
        Ok(crate::secrets::MachinePolicyLoad::NotInitialized) => {
            let mut map = match extract_machine_policy_from_conn(conn) {
                Ok(m) => m,
                Err(e) => {
                    return (
                        true,
                        Some(format!("读取初始机器配置失败（{e}），已启用严格隐私保护模式")),
                    );
                }
            };
            let warn_msg = if is_custom_dir {
                sanitize_legacy_custom_policy_map(Some(conn), &mut map)
            } else {
                None
            };
            if let Err(e) = crate::secrets::save_authoritative_machine_policy(config_dir, &map) {
                return (
                    true,
                    Some(format!("初始化本机安全配置失败（{e}），已启用严格隐私保护模式")),
                );
            }
            if let Err(e) = write_machine_policy_to_conn(conn, &map, None) {
                return (
                    false,
                    Some(format!("回写初始机器配置失败（{e}），当前以本机安全配置为准")),
                );
            }
            (false, warn_msg)
        }
        Err(err) => (
            true,
            Some(format!(
                "校验本机安全配置失败（{err}），已进入严格隐私保护模式并禁用高权限外部引擎"
            )),
        ),
    }
}

fn sweep_tombstones_under_lock(
    conn: &Connection,
    root: &Path,
    fail_on_locked: bool,
) -> Result<(), String> {
    let tombstones: Vec<(i64, String, String)> = conn
        .prepare("SELECT id, image_path, thumb_path FROM clips WHERE deleted_at = 1")
        .map_err(error)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(error)?;
    if tombstones.is_empty() {
        return Ok(());
    }
    let (active_imgs, _) = collect_referenced_managed_names(conn, root)?;
    let images_dir = root.join("images");
    if images_dir.exists() {
        ensure_dir_not_reparse(&images_dir, "受管图片目录")?;
    }
    let images_canon = images_dir.canonicalize().ok();
    for (id, img, thumb) in tombstones {
        let mut row_all_gone = true;
        for raw in [&img, &thumb] {
            if raw.is_empty() {
                continue;
            }
            let Some(rel) = strip_local_managed_prefix(raw, root) else {
                if fail_on_locked {
                    return Err("存在路径异常的待擦除敏感截图墓碑，为防止隐私残留已中止迁移".into());
                }
                row_all_gone = false;
                continue;
            };
            let Some(fname) = rel.file_name().and_then(|s| s.to_str()) else {
                if fail_on_locked {
                    return Err("存在文件名异常的待擦除敏感截图墓碑，已中止迁移".into());
                }
                row_all_gone = false;
                continue;
            };
            if !is_managed_image_filename(fname) {
                if fail_on_locked {
                    return Err("待擦除墓碑指向非受管命名文件，为保护用户文件已中止迁移".into());
                }
                row_all_gone = false;
                continue;
            }
            if active_imgs.contains(&fname.to_ascii_lowercase()) {
                continue;
            }
            let candidate = root.join(&rel);
            if is_reparse_or_symlink(&candidate)? {
                return Err("待擦除的受管图片路径包含重解析点，已拒绝迁移".into());
            }
            if matches!(candidate.try_exists(), Ok(true)) {
                if let (Ok(cand_canon), Some(ref img_c)) = (candidate.canonicalize(), &images_canon) {
                    if cand_canon.parent() != Some(img_c.as_path()) {
                        return Err("待擦除图片解析父目录越界，已拒绝迁移".into());
                    }
                }
                let _ = remove_file_with_retry(&candidate);
            }
            if !matches!(candidate.try_exists(), Ok(false)) {
                if fail_on_locked {
                    return Err("存在待物理擦除的敏感截图正被系统占用，请关闭占用程序后再更改目录".into());
                }
                row_all_gone = false;
            }
        }
        if row_all_gone {
            conn.execute("DELETE FROM clips WHERE id = ?1 AND deleted_at = 1", [id])
                .map_err(error)?;
        }
    }
    Ok(())
}

fn collect_referenced_managed_names(
    conn: &Connection,
    base: &Path,
) -> Result<(std::collections::HashSet<String>, std::collections::HashSet<String>), String> {
    collect_referenced_managed_names_any(conn, &[base])
}

fn collect_referenced_managed_names_any(
    conn: &Connection,
    bases: &[&Path],
) -> Result<(std::collections::HashSet<String>, std::collections::HashSet<String>), String> {
    let mut imgs = std::collections::HashSet::new();
    let mut icons = std::collections::HashSet::new();
    for column in ["image_path", "thumb_path", "source_exe"] {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {column} FROM clips WHERE deleted_at != 1 AND {column} != ''"
            ))
            .map_err(error)?;
        let mut rows = stmt.query([]).map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            let p: String = row.get(0).map_err(error)?;
            let matched = bases.iter().find_map(|b| strip_local_managed_prefix(&p, b));
            if let Some(rel) = matched {
                let Some(fname) = rel.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if column == "source_exe" {
                    icons.insert(fname.to_ascii_lowercase());
                } else {
                    imgs.insert(fname.to_ascii_lowercase());
                }
            }
        }
    }
    Ok((imgs, icons))
}

#[derive(Default)]
struct RelocateRollbackGuard {
    committed: bool,
    target_dir: Option<PathBuf>,
    target_existed: bool,
    images_existed: bool,
    icons_existed: bool,
    created_files: Vec<(PathBuf, u64, [u8; 32])>,
    created_db: Option<(PathBuf, u64, [u8; 32])>,
    prev_target_backup: Option<(PathBuf, PathBuf, u64, [u8; 32])>,
    stage: Option<TempDir>,
}

impl RelocateRollbackGuard {
    fn new(target: &Path, target_existed: bool) -> Self {
        Self {
            committed: false,
            target_dir: Some(target.to_path_buf()),
            target_existed,
            images_existed: target.join("images").exists(),
            icons_existed: target.join("app_icons").exists(),
            created_files: Vec::new(),
            created_db: None,
            prev_target_backup: None,
            stage: None,
        }
    }
    fn preserve_all_placed_target_artifacts(&mut self) {
        self.created_db = None;
        self.created_files.clear();
        self.target_existed = true;
        self.target_dir = None;
    }

    fn commit(&mut self) {
        self.committed = true;
        let _ = self.stage.take();
    }
    /// 执行显式可诊断回滚：若恢复原目标数据库失败，立即冻结并永久保留暂存目录中的原库完整副本与已复制资源，在错误消息中告知准确恢复路径
    fn rollback_now(&mut self, cause: String) -> String {
        if self.committed {
            return cause;
        }
        if let Some((backup_src, target_db, len, hash)) = self.prev_target_backup.take() {
            let restored = is_regular_non_reparse_file(&backup_src)
                && !has_db_sidecars(&target_db)
                && remove_verified_file_atomic(&target_db, len, &hash).removed_or_absent()
                && move_file_no_overwrite(&backup_src, &target_db).is_ok();
            if !restored {
                // 不覆盖外部改动，不销毁暂存目录中的原库备份及新库引用的资源。
                if let Some(stage) = self.stage.take() {
                    std::mem::forget(stage);
                }
                self.committed = true;
                return format!(
                    "{cause}（目标库已变更或被占用，原目标数据库完整备份已保全于 {}）",
                    backup_src.display()
                );
            }
        } else if let Some((created_db, len, hash)) = self.created_db.take() {
            if has_db_sidecars(&created_db)
                || !remove_verified_file_atomic(&created_db, len, &hash).removed_or_absent()
            {
                self.committed = true;
                return format!(
                    "{cause}（新建数据库已变更或被占用，已保留数据库及资源 {}）",
                    created_db.display()
                );
            }
        }
        let mut cause = cause;
        for (file, len, hash) in self.created_files.drain(..).rev() {
            if !remove_verified_file_atomic(&file, len, &hash).removed_or_absent() {
                cause.push_str(&format!("（已保留变更或被占用的资源 {}）", file.display()));
            }
        }
        let _ = self.stage.take();
        if let Some(target) = self.target_dir.take() {
            if !self.icons_existed {
                let _ = fs::remove_dir(target.join("app_icons"));
            }
            if !self.images_existed {
                let _ = fs::remove_dir(target.join("images"));
            }
            if !self.target_existed {
                let _ = fs::remove_dir(target);
            }
        }
        self.committed = true;
        cause
    }
}

impl Drop for RelocateRollbackGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.rollback_now(String::new());
        }
    }
}

type VerifiedMigratedAsset = (PathBuf, PathBuf, u64, [u8; 32]);

// 只登记本次原子放置的文件。并发出现的同内容文件归原创建者所有。
fn install_verified_asset(
    source: &Path,
    target: &Path,
    stage: &Path,
    len: u64,
    hash: &[u8; 32],
) -> Result<bool, String> {
    let temp = stage.join(format!("asset-{}.tmp", NEXT.fetch_add(1, Ordering::Relaxed)));
    let mut src = File::open(source).map_err(error)?;
    let mut dst = File::create_new(&temp).map_err(error)?;
    std::io::copy(&mut src, &mut dst).map_err(error)?;
    dst.sync_all().map_err(error)?;
    drop(dst);
    if sha256_file(&temp)? != (len, *hash) {
        return Err("暂存资源文件复制校验失败".into());
    }
    match move_file_no_overwrite(&temp, target) {
        Ok(()) => Ok(true),
        Err(_) if sha256_file(target).is_ok_and(|fp| fp == (len, *hash)) => Ok(false),
        Err(e) => Err(format!("无法安全放置资源文件 {}：{e}", target.display())),
    }
}

fn plan_managed_subdir(
    old_root: &Path,
    new_root: &Path,
    sub_name: &str,
    is_images: bool,
    referenced: &std::collections::HashSet<String>,
    planned: &mut Vec<VerifiedMigratedAsset>,
    verified_out: &mut Vec<VerifiedMigratedAsset>,
) -> Result<(), String> {
    let src = old_root.join(sub_name);
    let dest = new_root.join(sub_name);
    if dest.exists() {
        ensure_dir_not_reparse(&dest, "目标资源子目录")?;
    }
    fs::create_dir_all(&dest).map_err(error)?;
    ensure_dir_not_reparse(&dest, "目标资源子目录")?;
    if !src.exists() {
        return Ok(());
    }
    ensure_dir_not_reparse(&src, "源资源子目录")?;
    let old_canon = old_root.canonicalize().map_err(error)?;
    let src_canon = src.canonicalize().map_err(error)?;
    if !crate::clipboard::path_under_dir(&src_canon, &old_canon) {
        return Err("源资源子目录解析路径超出当前存储根目录，已拒绝迁移".into());
    }
    let new_canon = new_root.canonicalize().map_err(error)?;
    let dest_canon = dest.canonicalize().map_err(error)?;
    if !crate::clipboard::path_under_dir(&dest_canon, &new_canon) {
        return Err("目标资源子目录解析路径超出目标存储根目录，已拒绝迁移".into());
    }

    for entry in fs::read_dir(&src).map_err(error)? {
        let entry = entry.map_err(error)?;
        let entry_path = entry.path();
        if is_reparse_or_symlink(&entry_path)? {
            continue;
        }
        let ft = entry.file_type().map_err(error)?;
        if !ft.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        // P0-02: 必须同时满足受管命名规范与数据库有效活动引用，既不迁移孤立无引用文件，也不触碰个人文件
        let managed = (if is_images {
            is_managed_image_filename(name_str)
        } else {
            is_managed_app_icon_filename(name_str)
        }) && referenced.contains(&name_str.to_ascii_lowercase());
        if !managed {
            continue;
        }
        let entry_canon = entry_path.canonicalize().map_err(error)?;
        if entry_canon.parent() != Some(src_canon.as_path()) {
            return Err("源受管资源解析路径越界，已中止迁移".into());
        }
        let (src_len, src_hash) = sha256_file(&entry_path)?;
        let target = dest.join(&name);
        if is_reparse_or_symlink(&target)? {
            return Err("目标目录中存在同名符号链接或重解析点，已中止迁移".into());
        }
        if target.exists() {
            if same_local_path(&entry_canon, &target) {
                return Err("目标资源与源资源指向同一物理路径，已中止迁移".into());
            }
            let (dst_len, dst_hash) = sha256_file(&target)?;
            if dst_len != src_len || dst_hash != src_hash {
                return Err(format!(
                    "目标目录中已存在同名但内容不同的资源文件 ({name_str})，为防止数据损坏已中止迁移"
                ));
            }
        } else {
            planned.push((entry_path, target, src_len, src_hash));
            continue;
        }
        verified_out.push((entry_path, target, src_len, src_hash));
    }
    Ok(())
}

fn remap_migrated_db_paths(conn: &Connection, old_root: &Path, target_root: &Path) -> Result<(), String> {
    let old_canon = old_root.canonicalize().unwrap_or_else(|_| old_root.to_path_buf());
    let tx = conn.unchecked_transaction().map_err(error)?;
    tx.execute("DELETE FROM clips WHERE deleted_at = 1", [])
        .map_err(error)?;
    for column in ["image_path", "thumb_path", "source_exe"] {
        let mut stmt = tx
            .prepare(&format!("SELECT id, {column} FROM clips WHERE {column} != ''"))
            .map_err(error)?;
        let mut rows = stmt.query([]).map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            let id: i64 = row.get(0).map_err(error)?;
            let p: String = row.get(1).map_err(error)?;
            if let Some(relative) = strip_local_managed_prefix(&p, old_root) {
                let mapped = target_root.join(relative).to_string_lossy().into_owned();
                tx.execute(
                    &format!("UPDATE clips SET {column} = ?1 WHERE id = ?2"),
                    params![mapped, id],
                )
                .map_err(error)?;
            } else if crate::clipboard::path_under_dir(Path::new(&p), old_root)
                || crate::clipboard::path_under_dir(Path::new(&p), &old_canon)
            {
                return Err(format!("受管资源路径无法安全重映射：{p}"));
            }
        }
    }
    tx.execute("UPDATE clips SET content = image_path WHERE kind = 'image'", [])
        .map_err(error)?;
    // P0-03: 校验外部目标库中所有文本与文件列表记录的 `hash` 与 `(kind, content)` 一致性，若被离线篡改导致哈希失配则重算修复或拒绝合并，防止同哈希冲突静默吞掉源正文
    let mismatched_text_files: Vec<(i64, String, String, String)> = {
        let mut hstmt = tx
            .prepare("SELECT id, kind, content, hash FROM clips WHERE kind IN ('text', 'files')")
            .map_err(error)?;
        let rows = hstmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(error)?
    };
    for (id, kind, content, stored_hash) in mismatched_text_files {
        let expected_hash = Storage::compute_kind_content_hash(&kind, &content);
        if stored_hash != expected_hash {
            let occupied: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM clips WHERE hash = ?1 AND id != ?2)",
                    params![expected_hash, id],
                    |r| r.get(0),
                )
                .map_err(error)?;
            if occupied {
                return Err("目标目录数据库中存在哈希与正文不一致且冲突的损坏记录，为防止数据丢失已中止合并".into());
            }
            tx.execute(
                "UPDATE clips SET hash = ?1 WHERE id = ?2",
                params![expected_hash, id],
            )
            .map_err(error)?;
        }
    }
    tx.commit().map_err(error)
}

fn sanitize_and_heal_external_target_db(
    tx: &Connection,
    target_root: &Path,
    config_dir: Option<&Path>,
) -> Result<(), String> {
    // 只清除外部墓碑记录，绝不信任其中的路径去物理删除文件。
    tx.execute("DELETE FROM clips WHERE deleted_at = 1", [])
        .map_err(error)?;
    // 对外部已有目标数据库实施与备份导入同等级的文件路径信任隔离（阻断 Phase A 提权与宿主机外部缩略图读取）
    tx.execute("UPDATE clips SET hash_ver = 3 WHERE kind = 'files'", [])
        .map_err(error)?;
    tx.execute("UPDATE clips SET image_path = '' WHERE kind != 'image'", [])
        .map_err(error)?;
    for column in ["image_path", "thumb_path", "source_exe"] {
        let is_images = column != "source_exe";
        let folder = if is_images { "images" } else { "app_icons" };
        let allowed_sub = target_root.join(folder);
        let mut stmt = tx
            .prepare(&format!(
                "SELECT id, {column} FROM clips WHERE {column} != ''"
            ))
            .map_err(error)?;
        let mut rows = stmt.query([]).map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            let id: i64 = row.get(0).map_err(error)?;
            let p: String = row.get(1).map_err(error)?;
            if is_unc_like(Path::new(&p)) {
                tx.execute(&format!("UPDATE clips SET {column} = '' WHERE id = ?1"), [id])
                    .map_err(error)?;
                continue;
            }
            let direct = Path::new(&p);
            if is_strict_managed_child_file(direct, &allowed_sub, is_images)
                || (column != "thumb_path"
                    && is_trusted_ecopaste_asset_path(direct, config_dir, is_images))
            {
                continue;
            }
            let healed = direct
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|fname| {
                    let rel = format!("{folder}/{fname}");
                    let candidate = allowed_sub.join(fname);
                    (resource_path(&rel, folder)
                        && is_strict_managed_child_file(&candidate, &allowed_sub, is_images))
                    .then(|| candidate.to_string_lossy().into_owned())
                });
            let next_val = healed.unwrap_or_default();
            tx.execute(
                &format!("UPDATE clips SET {column} = ?1 WHERE id = ?2"),
                params![next_val, id],
            )
            .map_err(error)?;
        }
    }
    tx.execute("UPDATE clips SET content = image_path WHERE kind = 'image'", [])
        .map_err(error)?;
    // P0-03: 校验外部目标库中所有文本与文件列表记录的 `hash` 与 `(kind, content)` 一致性，若被离线篡改导致哈希失配则重算修复或拒绝合并，防止同哈希冲突静默吞掉源正文
    let mismatched_text_files: Vec<(i64, String, String, String)> = {
        let mut hstmt = tx
            .prepare("SELECT id, kind, content, hash FROM clips WHERE kind IN ('text', 'files')")
            .map_err(error)?;
        let rows = hstmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(error)?
    };
    for (id, kind, content, stored_hash) in mismatched_text_files {
        let expected_hash = Storage::compute_kind_content_hash(&kind, &content);
        if stored_hash != expected_hash {
            let occupied: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM clips WHERE hash = ?1 AND id != ?2)",
                    params![expected_hash, id],
                    |r| r.get(0),
                )
                .map_err(error)?;
            if occupied {
                return Err("目标目录数据库中存在哈希与正文不一致且冲突的损坏记录，为防止数据丢失已中止合并".into());
            }
            tx.execute(
                "UPDATE clips SET hash = ?1 WHERE id = ?2",
                params![expected_hash, id],
            )
            .map_err(error)?;
        }
    }
    Ok(())
}

fn reconcile_target_cleanup(root: &Path, conn: Option<&Connection>, is_bootstrap: bool) -> Result<(), String> {
    let marker = root.join(CLEANUP_PENDING);
    if is_reparse_or_symlink(&marker)? {
        return Err("目标目录包含重解析点清理标记，已拒绝操作".into());
    }
    let previous = crate::storage::previous_dir(root);
    if !may_exist(&previous) {
        if marker.try_exists().map_err(error)? {
            fs::remove_file(&marker).map_err(error)?;
        }
        return Ok(());
    }
    let Some(conn) = conn else {
        return Err("目标目录存在历史回滚备份，已中止迁移".into());
    };
    if !marker.try_exists().map_err(error)? {
        return Err("目标目录存在缺少清理凭证的历史回滚备份，已中止合并".into());
    }
    let receipt = parse_cleanup_receipt(&fs::read(&marker).map_err(error)?, root, &previous, is_bootstrap)
        .ok_or("目标目录的历史回滚凭证无效，已保留回滚备份")?;
    if Storage::db_instance_id(conn)? != receipt.installed_db_instance_id {
        return Err("目标数据库实例与清理凭证不匹配，已保留历史回滚备份".into());
    }
    retry_cleanup_with_conn(root, Some(conn), is_bootstrap);
    if may_exist(&marker) || may_exist(&previous) {
        return Err("目标目录存在尚未完成清理的历史回滚备份（文件仍被占用），请关闭占用程序后重试".into());
    }
    Ok(())
}

fn is_dir_ready_for_direct_migrate(dir: &Path, is_bootstrap: bool) -> Result<bool, String> {
    // 重置时允许引导目录保留指针、卷凭证、迁移日志及用户自己的文件。
    if is_bootstrap || !dir.exists() {
        return Ok(true);
    }
    ensure_dir_not_reparse(dir, "目标存储目录")?;
    for entry in fs::read_dir(dir).map_err(error)? {
        let entry = entry.map_err(error)?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if matches!(name.as_str(), ".litepaste-managed-root" | CLEANUP_PENDING)
            && is_regular_non_reparse_file(&entry.path())
        {
            continue;
        }
        return Ok(false);
    }
    Ok(true)
}

fn validate_relocate_destination(effective: &Path, old_root: &Path, config_dir: Option<&Path>) -> Result<(), String> {
    if !effective.is_absolute() {
        return Err("存储目录必须为本机绝对路径".into());
    }
    if is_unc_like(effective) {
        return Err("不支持将存储目录设为网络共享路径 (UNC)，请选择本机磁盘目录".into());
    }
    if is_drive_root(effective) {
        return Err("不能直接使用磁盘根目录作为存储目录".into());
    }
    ensure_dir_not_reparse(old_root, "当前存储目录")?;
    let mut cursor = Some(effective);
    while let Some(p) = cursor {
        if p.exists() && !is_drive_root(p) {
            ensure_dir_not_reparse(p, "目标目录路径")?;
        }
        cursor = p.parent();
    }
    if !same_local_path(effective, old_root)
        && local_path_under_dir(effective, old_root)
    {
        return Err("不能将存储目录迁移到当前存储目录的子文件夹内".into());
    }
    let temp = std::env::temp_dir();
    if same_local_path(effective, &temp)
        || effective
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.starts_with("LitePaste-offline-fallback-"))
    {
        return Err("不能将系统临时目录设为长期存储目录".into());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            if same_local_path(effective, exe_dir) {
                return Err("不能直接将程序安装根目录设为数据存储目录".into());
            }
            for reserved in [exe_dir.join("ocr"), exe_dir.join("docs")] {
                if local_path_under_dir(effective, &reserved) {
                    return Err("不能将存储目录设在程序运行组件目录内".into());
                }
            }
        }
    }
    if let Some(cfg_dir) = config_dir {
        if local_path_under_dir(effective, cfg_dir) {
            return Err("不能将存储目录设在应用安全配置目录 (config) 内".into());
        }
    }
    Ok(())
}

fn write_or_clear_data_root_pointer(bootstrap: &Path, effective_target: &Path) -> Result<(), String> {
    if same_local_path(effective_target, bootstrap) {
        return restore_pointer_bytes(bootstrap, &PointerBytes::default());
    }
    let serial = volume_serial_for_existing_dir(effective_target).ok_or("无法读取目标存储卷身份标识")?;
    write_custom_root_pointer(bootstrap, effective_target, serial)
}

fn write_journal_pointer(bootstrap: &Path, target: &Path, doc: &serde_json::Value) -> Result<(), String> {
    let Some(value) = doc.get("target_volume_serial") else {
        return write_or_clear_data_root_pointer(bootstrap, target);
    };
    let serial = valid_volume_serial(value).ok_or("迁移日志的卷身份标识无效")?;
    if volume_serial_for_existing_dir(target) != Some(serial) {
        return Err("目标存储卷已变更或离线，已中止切换".into());
    }
    if same_local_path(target, bootstrap) {
        return restore_pointer_bytes(bootstrap, &PointerBytes::default());
    }
    write_custom_root_pointer(bootstrap, target, serial)
}

fn write_custom_root_pointer(bootstrap: &Path, target: &Path, serial: u32) -> Result<(), String> {
    let plain = serde_json::to_vec(&serde_json::json!({
        "v": 1, "boot": normalize_local_key(bootstrap), "root": normalize_local_key(target),
        "volume_serial": serial,
    })).map_err(error)?;
    let next = PointerBytes {
        path: Some(clean_local_path(target).to_string_lossy().as_bytes().to_vec()),
        volume: Some(crate::secrets::dpapi_seal_local_receipt(&plain)?),
    };
    restore_pointer_bytes(bootstrap, &next)
}

pub fn verify_configured_root_volume(bootstrap: &Path, configured_path: &Path) -> bool {
    let file = bootstrap.join(DATA_ROOT_VOLUME_FILE);
    if !may_exist(&file) {
        return true; // 兼容仅有 data_root.txt 的旧版安装。
    }
    if !is_regular_non_reparse_file(&file) || is_unc_like(configured_path) {
        return false;
    }
    let Ok(sealed) = fs::read(file) else { return false };
    let Ok(plain) = crate::secrets::dpapi_open_local_receipt(&sealed) else { return false };
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&plain) else { return false };
    let Some(serial) = valid_volume_serial(&doc["volume_serial"]) else { return false };
    doc["v"].as_u64() == Some(1) && doc["boot"] == normalize_local_key(bootstrap)
        && volume_serial_for_existing_dir(configured_path) == Some(serial)
        && doc["root"] == normalize_local_key(configured_path)
}

fn remove_file_with_retry(path: &Path) -> bool {
    if is_reparse_or_symlink(path).unwrap_or(true) {
        return false;
    }
    if !is_regular_non_reparse_file(path) {
        return !path.exists();
    }
    for attempt in 0..3 {
        if is_reparse_or_symlink(path).unwrap_or(true) {
            return false;
        }
        if fs::remove_file(path).is_ok() || !path.exists() {
            return true;
        }
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }
    !path.exists()
}

fn db_state_fingerprint(conn: &Connection) -> Result<(i64, i64, i64, i64), String> {
    let dv: i64 = conn
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .map_err(error)?;
    let (cnt, max_id, max_upd): (i64, i64, i64) = conn
        .query_row(
            "SELECT COUNT(*), COALESCE(MAX(id), 0), COALESCE(MAX(updated_at), 0) FROM clips",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(error)?;
    Ok((dv, cnt, max_id, max_upd))
}

// 固定行序、类型和长度，避免不同字段组合拼出相同字节流。FTS 索引由正文重建。
fn full_db_content_digest(conn: &Connection) -> Result<[u8; 32], String> {
    use rusqlite::types::ValueRef;

    fn field(hash: &mut Sha256, tag: u8, bytes: &[u8]) {
        hash.update([tag]);
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }

    let tx = conn.unchecked_transaction().map_err(error)?;
    let mut hash = Sha256::new();
    let mut digest_query = |sql: &str| -> rusqlite::Result<()> {
        field(&mut hash, b'Q', sql.as_bytes());
        let mut stmt = tx.prepare(sql)?;
        let columns = stmt.column_count();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            field(&mut hash, b'R', &(columns as u64).to_le_bytes());
            for i in 0..columns {
                match row.get_ref(i)? {
                    ValueRef::Null => field(&mut hash, b'N', &[]),
                    ValueRef::Integer(v) => field(&mut hash, b'I', &v.to_le_bytes()),
                    ValueRef::Real(v) => field(&mut hash, b'F', &v.to_le_bytes()),
                    ValueRef::Text(v) => field(&mut hash, b'T', v),
                    ValueRef::Blob(v) => field(&mut hash, b'B', v),
                }
            }
        }
        Ok(())
    };
    digest_query(
        "SELECT type, name, tbl_name, COALESCE(sql, '') FROM main.sqlite_master
         WHERE name NOT GLOB 'sqlite_*' ORDER BY type, name",
    ).map_err(error)?;
    {
        let mut tables = tx.prepare(
            "SELECT name FROM pragma_table_list
             WHERE schema='main' AND type='table' AND name NOT GLOB 'sqlite_*' ORDER BY name",
        ).map_err(error)?;
        let names = tables.query_map([], |r| r.get::<_, String>(0)).map_err(error)?;
        for name in names {
            let name = name.map_err(error)?;
            let table = name.replace('"', "\"\"");
            let order = match name.as_str() {
                "clips" | "groups" => "id",
                "clip_payloads" => "clip_id",
                "settings" => "key",
                _ => "rowid",
            };
            digest_query(&format!("SELECT * FROM main.\"{table}\" ORDER BY {order}")).map_err(error)?;
        }
    }
    tx.commit().map_err(error)?;
    Ok(hash.finalize().into())
}

fn pin_regular_file(path: &Path) -> Option<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

    let file = File::options().read(true).share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(path).ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.file_attributes() & ATTR_REPARSE_POINT == 0).then_some(file)
}

fn verify_retired_db(path: &Path, expected_digest: &[u8; 32]) -> Option<(u64, [u8; 32])> {
    // 同时禁止写入和替换，保证物理指纹和只读 SQLite 快照来自同一个文件。
    let mut guard = pin_regular_file(path)?;
    let fingerprint = sha256_handle(&mut guard).ok()?;
    let ro = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let matches = full_db_content_digest(&ro).ok().as_ref() == Some(expected_digest);
    drop(ro);
    drop(guard);
    matches.then_some(fingerprint)
}

fn may_exist(path: &Path) -> bool {
    !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

fn has_db_sidecars(db: &Path) -> bool {
    ["litepaste.db-wal", "litepaste.db-shm", "litepaste.db-journal"]
        .iter()
        .any(|name| may_exist(&db.with_file_name(name)))
}

fn old_dir_has_live_db_files(old_root: &Path) -> bool {
    let db = old_root.join("litepaste.db");
    may_exist(&db) || has_db_sidecars(&db)
}

fn purge_old_managed_data_dir(
    old_root: &Path,
    new_root: &Path,
    bootstrap: &Path,
    verified_assets: &[VerifiedMigratedAsset],
    preserve_old_db: bool,
    retired_db: Option<(&Path, u64, [u8; 32])>,
) -> bool {
    if same_local_path(old_root, new_root)
        || local_path_under_dir(new_root, old_root)
        || is_unc_like(old_root)
        || is_drive_root(old_root)
        || !is_regular_non_reparse_file(&new_root.join("litepaste.db"))
        || !old_root.is_dir()
        || is_reparse_or_symlink(old_root).unwrap_or(true)
    {
        return true;
    }
    // 严格清扫已移除空队列，重新出现的凭证必须留给原目录处理。
    if preserve_old_db || may_exist(&old_root.join(ORPHAN_ASSETS_PENDING)) {
        return false;
    }
    if let Ok(exe) = std::env::current_exe() {
        if exe.parent().is_some_and(|dir| same_local_path(old_root, dir)) {
            return true;
        }
    }
    // P0-01: 旧库已在切换瞬间重命名为 `.litepaste-retired-*.db`；若原路径再次出现新的 `litepaste.db` 或附属日志，说明外部同步/新使用者已创建新库，必须立即中止清理以保全全部文件
    if old_dir_has_live_db_files(old_root) {
        return false;
    }
    let Ok(old_canon) = old_root.canonicalize() else {
        return false;
    };
    let is_bootstrap = same_local_path(old_root, bootstrap);

    let mut all_clean = true;
    // 1. P0-08: 删除前同时复核源文件与目标文件的非重解析点身份、直属目录边界以及完整 SHA-256 内容指纹；任何一端被替换或旧目录出现新数据库即立即停止清理
    for (src_file, dest_file, expected_len, expected_hash) in verified_assets {
        if old_dir_has_live_db_files(old_root) {
            return false;
        }
        if is_reparse_or_symlink(src_file).unwrap_or(true)
            || is_reparse_or_symlink(dest_file).unwrap_or(true)
        {
            all_clean = false;
            continue;
        }
        if let Some(parent) = src_file.parent() {
            if is_reparse_or_symlink(parent).unwrap_or(true) {
                all_clean = false;
                continue;
            }
        }
        let Ok(src_canon) = src_file.canonicalize() else {
            continue;
        };
        if !crate::clipboard::path_under_dir(&src_canon, &old_canon) {
            all_clean = false;
            continue;
        }
        let Some(_dest_pin) = open_verified_readonly_pin(dest_file, *expected_len, expected_hash) else {
            all_clean = false;
            continue;
        };
        if !remove_verified_file_atomic(src_file, *expected_len, expected_hash).removed_or_absent() {
            all_clean = false;
        }
    }
    if old_dir_has_live_db_files(old_root) {
        return false;
    }
    for sub in ["images", "app_icons"] {
        let sub_dir = old_root.join(sub);
        if sub_dir.is_dir() && !is_reparse_or_symlink(&sub_dir).unwrap_or(true) {
            let _ = fs::remove_dir(&sub_dir);
        }
    }

    // 2. P0-01: 仅删除经指纹复核确认的退役旧数据库句柄路径与普通受管根标记，绝不按原名删除 `litepaste.db*`；
    //    严格保留引导目录的指针和卷凭证、所有恢复隔离库 (litepaste.db.corrupt-*) 与历史迁移快照 (pre_v06.db.bak*)
    if let Some((retired, len, hash)) = retired_db {
        if old_dir_has_live_db_files(old_root)
            || !remove_verified_file_atomic(retired, len, &hash).removed_or_absent()
        {
            return false;
        }
    }
    let managed_marker = old_root.join(".litepaste-managed-root");
    let marker_bytes = b"LitePaste\n";
    if !remove_verified_file_atomic(
        &managed_marker,
        marker_bytes.len() as u64,
        &Sha256::digest(marker_bytes).into(),
    ).removed_or_absent() {
        all_clean = false;
    }

    if !is_bootstrap && !old_dir_has_live_db_files(old_root) {
        let _ = fs::remove_dir(old_root);
    }
    all_clean
}

fn resolve_trusted_relocate_image_path(
    raw: &str,
    effective_root: &Path,
    eco_roots: &[PathBuf],
) -> Option<PathBuf> {
    use std::path::Component;
    let raw = raw.trim();
    let path = Path::new(raw);
    if raw.is_empty()
        || is_unc_like(path)
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    let candidate = effective_root.join(path);
    let images = effective_root.join("images");
    // 先按路径排除外部文件，再检查各级重解析点和最终规范路径。
    let managed = crate::clipboard::path_under_dir(&candidate, &images)
        && candidate.file_name()?.to_str().is_some_and(is_managed_image_filename);
    let eco = crate::clipboard::is_image_file_path(raw)
        && eco_roots.iter().any(|root| crate::clipboard::path_under_dir(&candidate, root));
    if !managed && !eco {
        return None;
    }
    for dir in candidate.ancestors().skip(1) {
        if !is_drive_root(dir) && is_reparse_or_symlink(dir).unwrap_or(true) {
            return None;
        }
    }
    if !is_regular_non_reparse_file(&candidate) {
        return None;
    }
    let canon = candidate.canonicalize().ok()?;
    let in_images = managed && images.canonicalize().is_ok_and(|d| canon.parent() == Some(&d));
    (in_images || (eco && matches_ecopaste_asset(&canon, eco_roots, true))).then_some(canon)
}

fn same_image_payload_for_hash(a: &Path, b: &Path, expected_hash: &str) -> bool {
    let (Ok(sa), Ok(sb)) = (sha256_file(a), sha256_file(b)) else {
        return false;
    };
    if sa == sb {
        return true;
    }
    let decode_hash = |p: &Path| -> Option<String> {
        let bytes = crate::clipboard::read_image_bytes(p).ok()?;
        match crate::clipboard::image_snapshot(
            bytes,
            String::new(),
            String::new(),
            crate::clipboard::SourceTrust::Relay,
        )? {
            crate::clipboard::ClipboardSnapshot::Image { hash, .. } => Some(hash),
            _ => None,
        }
    };
    matches!(
        (decode_hash(a), decode_hash(b)),
        (Some(ha), Some(hb)) if ha == expected_hash && hb == expected_hash
    )
}

pub fn relocate_data_dir(storage: &Storage, target: &Path) -> Result<RelocateReport, String> {
    let cfg_dir = storage.paths.config_dir.clone();
    relocate_to_target(
        storage,
        target,
        &storage.paths.bootstrap,
        cfg_dir.as_deref(),
        false,
    )
}

pub fn reset_data_dir_to_default(storage: &Storage) -> Result<RelocateReport, String> {
    let bootstrap = storage.paths.bootstrap.clone();
    let cfg_dir = storage.paths.config_dir.clone();
    relocate_to_target(storage, &bootstrap, &bootstrap, cfg_dir.as_deref(), true)
}

#[cfg(test)]
fn relocate_at(storage: &Storage, target: &Path, bootstrap: &Path) -> Result<RelocateReport, String> {
    let is_reset = same_local_path(target, bootstrap);
    relocate_to_target(storage, target, bootstrap, None, is_reset)
}

fn check_database(conn: &Connection) -> Result<(), String> {
    let check: String = conn.query_row("PRAGMA main.quick_check(1)", [], |r| r.get(0)).map_err(error)?;
    if check != "ok" {
        return Err("目标目录中的 litepaste.db 完整性校验未通过".into());
    }
    Ok(())
}

fn expected_column_type(table: &str, name: &str) -> Option<&'static str> {
    match (table, name) {
        ("clips", "kind" | "content" | "preview" | "ocr_text" | "hash" | "image_path"
            | "thumb_path" | "source_app" | "note" | "sub_kind" | "source_exe")
        // v0.3 的 EcoPaste 分组导入会写入 eco_id。
        | ("groups", "name" | "eco_id")
        | ("settings", "key" | "value") => Some("TEXT"),
        ("clips", "id" | "width" | "height" | "char_count" | "pinned" | "created_at" | "updated_at"
            | "deleted_at" | "top_pinned" | "group_id" | "use_count" | "rich_flags" | "is_sensitive" | "hash_ver")
        | ("groups", "id" | "sort_order" | "created_at")
        | ("clip_payloads", "clip_id") => Some("INTEGER"),
        ("clip_payloads", "html_blob" | "rtf_blob") => Some("BLOB"),
        _ => None,
    }
}

fn has_unknown_user_tables(conn: &Connection) -> Result<bool, String> {
    if !crate::storage::is_valid_litepaste_clips_fts(conn)? {
        return Ok(true);
    }
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_list
         WHERE schema='main' AND lower(name) NOT GLOB 'sqlite_*'
           AND lower(name)!='clips_fts' AND lower(name) NOT GLOB 'clips_fts_*'
           AND (type!='table' OR lower(name) NOT IN ('clips','groups','settings','clip_payloads')))",
        [], |r| r.get(0),
    ).map_err(error)
}

fn has_unknown_user_columns(conn: &Connection) -> Result<bool, String> {
    let mut stmt = conn.prepare("SELECT name FROM pragma_table_xinfo(?1,'main')").map_err(error)?;
    for table in ["clips", "groups", "clip_payloads", "settings"] {
        let mut rows = stmt.query([table]).map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            let name: String = row.get(0).map_err(error)?;
            if expected_column_type(table, &name).is_none() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn check_merge_source(conn: &Connection) -> Result<(), String> {
    if has_unknown_user_tables(conn)? || has_unknown_user_columns(conn)? {
        return Err("当前数据库包含更高版本或扩展字段/数据表，不支持合并至已有数据库，请选择空目录迁移".into());
    }
    Ok(())
}

fn valid_capture_default(table: &str, name: &str, default: Option<&str>) -> bool {
    let mut value = default.unwrap_or_default().trim();
    while let Some(inner) = value.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        value = inner.trim();
    }
    match (table, name) {
        ("clips", "ocr_text" | "note" | "sub_kind" | "source_exe" | "image_path" | "thumb_path" | "source_app")
        | ("groups", "eco_id") => matches!(value, "''" | "\"\""),
        ("clips", "deleted_at" | "width" | "height" | "char_count" | "pinned" | "top_pinned"
            | "group_id" | "use_count" | "rich_flags" | "is_sensitive" | "hash_ver")
        | ("groups", "sort_order") => value.strip_prefix('+').unwrap_or(value).trim().parse::<u64>() == Ok(0),
        _ => true,
    }
}

fn check_litepaste_schema(conn: &Connection, merging: bool) -> Result<(), String> {
    if merging && has_unknown_user_tables(conn)? {
        return Err("目标数据库包含未知业务表，为防止数据损坏已拒绝合并".into());
    }
    let invalid = "目标数据库不符合 LitePaste 表结构或包含异常约束，已拒绝合并";
    let unsafe_objects: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_master WHERE type='view' OR
            (type='trigger' AND (tbl_name!='clips' OR name NOT IN
                ('clips_ai','clips_ad','clips_au','clips_payload_delete'))))",
        [], |r| r.get(0),
    ).map_err(error)?;
    if unsafe_objects {
        return Err("目标目录数据库包含未知触发器或视图，已拒绝合并".into());
    }
    let base = [
        "id", "kind", "content", "preview", "ocr_text", "hash", "image_path", "thumb_path",
        "width", "height", "char_count", "source_app", "pinned", "created_at", "updated_at",
    ];
    for (table, required, pk, unique) in [
        ("clips", base.as_slice(), "id", "hash"),
        ("groups", &["id", "name", "sort_order", "created_at"][..], "id", "name"),
        ("clip_payloads", &["clip_id", "html_blob", "rtf_blob"][..], "clip_id", "clip_id"),
        ("settings", &["key", "value"][..], "key", "key"),
    ] {
        let ddl: Option<String> = conn.query_row(
            "SELECT sql FROM main.sqlite_master WHERE name=?1 COLLATE NOCASE", [table], |r| r.get(0),
        ).optional().map_err(error)?;
        let Some(ddl) = ddl else {
            if table == "clips" { return Err(invalid.into()); }
            continue;
        };
        let normalized = ddl.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
        let ordinary: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=?1
                    AND type='table' AND wr=0)
             AND NOT EXISTS(SELECT 1 FROM pragma_foreign_key_list(?1))",
            [table], |r| r.get(0),
        ).map_err(error)?;
        if !ordinary || ["WITHOUT ROWID", "FOREIGN KEY", "ON CONFLICT", "/*", "--"]
            .iter().any(|s| normalized.contains(*s))
        {
            return Err(invalid.into());
        }
        let mut cols = conn.prepare("SELECT name,type,[notnull],dflt_value,pk,hidden FROM pragma_table_xinfo(?1)").map_err(error)?;
        let mut rows = cols.query([table]).map_err(error)?;
        let mut found = std::collections::HashSet::new();
        while let Some(row) = rows.next().map_err(error)? {
            let name: String = row.get(0).map_err(error)?;
            let ty: String = row.get(1).map_err(error)?;
            let not_null: bool = row.get(2).map_err(error)?;
            let default: Option<String> = row.get(3).map_err(error)?;
            let rank: i64 = row.get(4).map_err(error)?;
            let hidden: i64 = row.get(5).map_err(error)?;
            let Some(expected) = expected_column_type(table, &name) else {
                // 空目录迁移完整复制源库，只有按列合并时才会丢失扩展字段。
                if merging {
                    return Err(invalid.into());
                }
                continue;
            };
            if hidden != 0 || rank != i64::from(name == pk) || !ty.trim().eq_ignore_ascii_case(expected)
                || (name != pk && !not_null) || !valid_capture_default(table, &name, default.as_deref())
            {
                return Err(invalid.into());
            }
            found.insert(name);
        }
        if !required.iter().all(|name| found.contains(*name)) {
            return Err(invalid.into());
        }

        // 字段名均来自上面的白名单，兼容尚未补齐可选列的旧库。
        let nulls = found.iter().map(|name| format!("[{name}] IS NULL")).collect::<Vec<_>>().join(" OR ");
        let has_null: bool = conn.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM main.[{table}] WHERE {nulls})"), [], |r| r.get(0),
        ).map_err(error)?;
        if has_null {
            return Err(invalid.into());
        }

        // INTEGER PRIMARY KEY 直接别名 rowid，不应另有主键索引。
        let mut indexes = conn.prepare(
            "SELECT name,partial,origin FROM pragma_index_list(?1) WHERE [unique]=1",
        ).map_err(error)?;
        let mut rows = indexes.query([table]).map_err(error)?;
        let mut has_unique = false;
        while let Some(row) = rows.next().map_err(error)? {
            let index: String = row.get(0).map_err(error)?;
            let partial: bool = row.get(1).map_err(error)?;
            let origin: String = row.get(2).map_err(error)?;
            let exact: bool = conn.query_row(
                "SELECT count(*)=1 AND count(CASE WHEN name=?2 THEN 1 END)=1 FROM pragma_index_info(?1)",
                params![index, unique], |r| r.get(0),
            ).map_err(error)?;
            if partial || !exact || (pk == "id" && origin == "pk") {
                return Err(invalid.into());
            }
            has_unique = true;
        }
        if pk != unique && !has_unique {
            return Err(invalid.into());
        }
    }
    Ok(())
}

fn open_immutable_database(db: &Path) -> Result<Connection, String> {
    let raw = db.to_str().ok_or("数据库路径编码无效")?;
    let path = raw.strip_prefix(r"\\?\").unwrap_or(raw).replace('\\', "/")
        .replace('%', "%25").replace('#', "%23").replace('?', "%3F");
    Connection::open_with_flags(
        format!("file:///{path}?immutable=1"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    ).map_err(error)
}

fn open_exclusive_target(db: &Path, merging: bool) -> Result<Connection, String> {
    use rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
    let version = sqlite_write_version(db).ok_or("目标目录中的 litepaste.db 不是有效的 SQLite 数据库")?;
    if version == 2 && !has_db_sidecars(db) {
        // 干净的 WAL 库即便只读打开也可能创建旁路文件，先只读筛查，再在排他锁内复核。
        let ro = open_immutable_database(db)?;
        check_litepaste_schema(&ro, merging)?;
    }
    let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(error)?;
    conn.set_db_config(SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true).map_err(error)?;
    conn.busy_timeout(std::time::Duration::from_secs(3)).map_err(error)?;
    conn.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE;")
        .map_err(|_| "目标目录中的数据库正被其他程序占用，请先关闭后再切换".to_string())?;
    if let Err(e) = check_database(&conn).and_then(|()| check_litepaste_schema(&conn, merging)) {
        let _ = conn.execute_batch("ROLLBACK; PRAGMA locking_mode=NORMAL;");
        return Err(e);
    }
    conn.execute_batch("COMMIT;").map_err(error)?;
    Ok(conn)
}

fn checkpoint_for_relocation(conn: &Connection) -> Result<(), String> {
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0)).map_err(error)?;
    if busy != 0 {
        return Err("目标目录数据库存在未释放的并发连接，已中止合并".into());
    }
    let mode: String = conn.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0)).map_err(error)?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err("无法安全归并目标数据库的 WAL 日志，已中止合并".into());
    }
    Ok(())
}

fn activate_relocated_connection(conn: &Connection, attached: bool) -> Result<(), String> {
    conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false).map_err(error)?;
    if attached {
        conn.execute_batch("DETACH DATABASE incoming").map_err(error)?;
        check_database(conn)?;
        checkpoint_for_relocation(conn)?;
    }
    // 在 DELETE 模式下先恢复普通锁，避免首次访问 WAL 后排他模式无法退出。
    conn.execute_batch(
        "PRAGMA locking_mode=NORMAL; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
         PRAGMA busy_timeout=3000; PRAGMA temp_store=MEMORY; BEGIN IMMEDIATE; COMMIT;",
    ).map_err(error)
}

#[derive(Default, PartialEq)]
struct PointerBytes {
    path: Option<Vec<u8>>,
    volume: Option<Vec<u8>>,
}

fn previous_pointer_bytes(bootstrap: &Path) -> Result<PointerBytes, String> {
    ensure_dir_not_reparse(bootstrap, "引导配置目录")?;
    let read = |name: &str| -> Result<Option<Vec<u8>>, String> {
        let path = bootstrap.join(name);
        if !may_exist(&path) {
            return Ok(None);
        }
        if !is_regular_non_reparse_file(&path) {
            return Err(format!("引导文件 {name} 不是普通文件或包含重解析点"));
        }
        fs::read(path).map(Some).map_err(error)
    };
    Ok(PointerBytes { path: read(DATA_ROOT_POINTER_FILE)?, volume: read(DATA_ROOT_VOLUME_FILE)? })
}

fn decode_pointer_bytes(value: &serde_json::Value) -> Result<Option<Vec<u8>>, String> {
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(raw) if raw.is_ascii() && raw.len().is_multiple_of(2) => {
            (0..raw.len()).step_by(2)
                .map(|i| u8::from_str_radix(&raw[i..i+2], 16).map_err(error))
                .collect::<Result<Vec<_>, _>>().map(Some)
        }
        _ => Err("迁移日志中的旧目录指针无效".into()),
    }
}

fn restore_pointer_bytes(bootstrap: &Path, next: &PointerBytes) -> Result<(), String> {
    let current = previous_pointer_bytes(bootstrap)?;
    let change = |name: &str, old: Option<&[u8]>, new: Option<&[u8]>| -> Result<(), String> {
        if old == new {
            return Ok(());
        }
        let path = bootstrap.join(name);
        if let Some(bytes) = new {
            return write_exclusive_temp_and_replace(bootstrap, name, &path, bytes);
        }
        if let Some(bytes) = old {
            let hash = Sha256::digest(bytes).into();
            if !remove_verified_file_atomic(&path, bytes.len() as u64, &hash).removed_or_absent() {
                return Err(format!("引导文件 {name} 已变更或被占用"));
            }
        }
        Ok(())
    };
    let pointer = (DATA_ROOT_POINTER_FILE, current.path.as_deref(), next.path.as_deref());
    let volume = (DATA_ROOT_VOLUME_FILE, current.volume.as_deref(), next.volume.as_deref());
    // 自定义路径先绑定卷，重置时先撤销路径。进程中断由迁移日志恢复两份原始字节。
    let (first, second) = if next.volume.is_some() { (volume, pointer) } else { (pointer, volume) };
    change(first.0, first.1, first.2)?;
    if let Err(cause) = change(second.0, second.1, second.2) {
        change(first.0, first.2, first.1)
            .map_err(|e| format!("{cause}，恢复原目录指针失败：{e}"))?;
        return Err(cause);
    }
    Ok(())
}

fn clear_relocation_marker(bootstrap: &Path, len: u64, hash: &[u8; 32]) -> Result<(), String> {
    if !remove_verified_file_atomic(&bootstrap.join(DATA_ROOT_PENDING_FILE), len, hash).removed_or_absent() {
        return Err("迁移日志已变更或被占用，已保留供下次启动复核".into());
    }
    Ok(())
}

pub fn relocation_pending(bootstrap: &Path) -> bool {
    may_exist(&bootstrap.join(DATA_ROOT_PENDING_FILE))
}

#[cfg(test)]
type VolumeSerialProbe = fn(&Path) -> Option<u32>;

#[cfg(test)]
thread_local! {
    pub static VOLUME_SERIAL_OVERRIDE: std::cell::Cell<Option<VolumeSerialProbe>> = const { std::cell::Cell::new(None) };
}

fn volume_serial_for_existing_dir(dir: &Path) -> Option<u32> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    #[cfg(test)]
    if let Some(probe) = VOLUME_SERIAL_OVERRIDE.with(std::cell::Cell::get) {
        return probe(dir).filter(|serial| *serial != 0);
    }

    // 目标目录可能尚未创建，只回溯确实不存在的路径。
    let probe = dir.ancestors().find(|path| may_exist(path))?;
    let wide: Vec<_> = probe.as_os_str().encode_wide().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()), FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, HANDLE::default(),
        )
    }.ok()?;
    let _file = unsafe { File::from_raw_handle(handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut info) }.ok()?;
    let attrs = info.dwFileAttributes;
    (attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 && attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
        && info.dwVolumeSerialNumber != 0).then_some(info.dwVolumeSerialNumber)
}

fn valid_volume_serial(value: &serde_json::Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok().filter(|serial| *serial != 0)
}

fn relocation_volume_matches(doc: &serde_json::Value, target: &Path) -> bool {
    // 仅未包含该字段的旧日志允许按路径恢复，显式空值不能解除绑定。
    doc.get("target_volume_serial").is_none_or(|value| {
        valid_volume_serial(value).is_some_and(|expected| volume_serial_for_existing_dir(target) == Some(expected))
    })
}

fn write_relocation_document(
    bootstrap: &Path, doc: &serde_json::Value, previous: Option<(u64, [u8; 32])>,
) -> Result<(u64, [u8; 32]), String> {
    fs::create_dir_all(bootstrap).map_err(error)?;
    let path = bootstrap.join(DATA_ROOT_PENDING_FILE);
    if let Some(expected) = previous {
        if !is_regular_non_reparse_file(&path) || sha256_file(&path)? != expected {
            return Err("迁移日志已变更，已中止切换".into());
        }
    } else if relocation_pending(bootstrap) {
        return Err(pending_relocation_error(bootstrap));
    }
    let sealed = crate::secrets::dpapi_seal_local_receipt(&serde_json::to_vec(doc).map_err(error)?)?;
    write_exclusive_temp_and_replace(bootstrap, DATA_ROOT_PENDING_FILE, &path, &sealed)?;
    Ok((sealed.len() as u64, Sha256::digest(&sealed).into()))
}

fn read_relocation_document(bootstrap: &Path) -> Result<(serde_json::Value, [u8; 32], u64), String> {
    let marker = bootstrap.join(DATA_ROOT_PENDING_FILE);
    let invalid = "目录迁移日志无效，已保留现场";
    if is_reparse_or_symlink(bootstrap)? || !is_regular_non_reparse_file(&marker) {
        return Err(invalid.into());
    }
    let sealed = fs::read(marker).map_err(error)?;
    let plain = crate::secrets::dpapi_open_local_receipt(&sealed)?;
    let doc: serde_json::Value = serde_json::from_slice(&plain).map_err(error)?;
    let target = Path::new(doc["target_root"].as_str().ok_or(invalid)?);
    if doc["v"].as_u64() != Some(1) || doc["boot"] != normalize_local_key(bootstrap)
        || !matches!(doc["mode"].as_str(), Some("merge" | "create"))
        || doc.get("target_volume_serial").is_some_and(|v| valid_volume_serial(v).is_none())
        || !target.is_absolute() || is_unc_like(target)
        || (relocation_needs_only_cleanup(&doc)
            && (doc["stage_dir_name"].as_str().is_none_or(str::is_empty) || !doc["copied_assets"].is_array()))
        || (doc["phase"] == "cleanup_only" && !doc["undo_assets"].is_boolean())
    {
        return Err(invalid.into());
    }
    Ok((doc, Sha256::digest(&sealed).into(), sealed.len() as u64))
}

fn relocation_needs_only_cleanup(doc: &serde_json::Value) -> bool {
    // 暂存尚未修改指针，清理阶段已完成裁决。两者都可沿用当前目录。
    matches!(doc["phase"].as_str(), Some("staging" | "cleanup_only"))
}

pub fn relocation_blocks_startup(bootstrap: &Path) -> bool {
    relocation_pending(bootstrap)
        && !read_relocation_document(bootstrap).is_ok_and(|(doc, _, _)| relocation_needs_only_cleanup(&doc))
}

fn pending_relocation_error(bootstrap: &Path) -> String {
    match read_relocation_document(bootstrap) {
        Ok((doc, _, _)) if relocation_needs_only_cleanup(&doc) => {
            if doc["target_root"].as_str().is_some_and(|root| Path::new(root).exists()) {
                "上次迁移的暂存文件尚未清理，请关闭占用程序后重试".into()
            } else {
                "存在离线磁盘上尚未完成清理的上次迁移暂存记录，请重新连接目标磁盘完成自动清理后再切换目录".into()
            }
        }
        _ => "已有未决迁移日志，已中止切换".into(),
    }
}

fn cleanup_relocation_stage_dir(stage: &Path) -> Result<bool, String> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let valid = stage.file_name().and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix(".litepaste-stage-")).and_then(|n| n.split_once('-'))
        .is_some_and(|(pid, seq)| digits(pid) && digits(seq));
    if !valid || is_reparse_or_symlink(stage)? {
        return Err("迁移暂存目录无效，已保留现场".into());
    }
    if !may_exist(stage) {
        return Ok(true);
    }
    let mut done = true;
    for entry in fs::read_dir(stage).map_err(error)? {
        let path = entry.map_err(error)?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let db = ["source.db", "migrated.db"].iter().any(|base| {
            matches!(name.strip_prefix(*base), Some("" | "-wal" | "-shm" | "-journal"))
        });
        let asset = name.strip_prefix("asset-").or_else(|| name.strip_prefix("asset_"))
            .and_then(|s| s.strip_suffix(".tmp")).is_some_and(digits);
        if db || asset {
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() && !is_reparse_or_symlink(&path)? => {
                    done &= remove_file_with_retry(&path);
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => done = false,
            }
        }
    }
    if done {
        let _ = fs::remove_dir(stage);
    }
    Ok(done)
}

// 旧库可能尚未补齐 source_exe、deleted_at。保守保留所有行引用的受管文件。
fn relocation_references(conn: &Connection) -> Result<std::collections::HashSet<String>, String> {
    let mut names = std::collections::HashSet::new();
    let mut stmt = conn.prepare("SELECT name FROM pragma_table_info('clips')").map_err(error)?;
    let columns = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(error)?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(error)?;
    if !columns.iter().any(|c| c == "image_path") || !columns.iter().any(|c| c == "thumb_path") {
        return Err("无法核对迁移目标图片引用".into());
    }
    for column in ["image_path", "thumb_path", "source_exe", "content"] {
        if !columns.iter().any(|c| c == column) {
            continue;
        }
        let filter = if column == "content" { " AND kind='image' COLLATE NOCASE" } else { "" };
        let mut stmt = conn.prepare(&format!(
            "SELECT {column} FROM main.clips WHERE {column}!=''{filter}"
        )).map_err(error)?;
        let mut rows = stmt.query([]).map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            let raw = row.get_ref(0).map_err(error)?.as_str().map_err(error)?;
            if let Some(name) = Path::new(raw).file_name().and_then(|n| n.to_str()) {
                names.insert(name.to_ascii_lowercase());
            }
        }
    }
    Ok(names)
}

fn cleanup_relocation_assets(
    target: &Path, doc: &mut serde_json::Value, active: Option<&Connection>,
) -> Result<bool, String> {
    let invalid = "迁移资源清单无效，已保留现场";
    let assets = doc["copied_assets"].as_array().ok_or(invalid)?;
    let db = target.join("litepaste.db");
    // 核对引用到实际删除期间，禁止其他连接新增引用或替换目标库。
    let mut _pin = None;
    let owned;
    let _tx;
    let mut refs = std::collections::HashSet::new();
    if !assets.is_empty() && may_exist(&db) {
        // 新建库已被放置或替换时，不能按失败的迁移删除它的资源。
        if doc["mode"] != "merge" {
            return Ok(true);
        }
        let conn = if let Some(c) = active.filter(|c| c.path().is_some_and(|p| same_local_path(Path::new(p), &db))) {
            _tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate).map_err(error)?;
            c
        } else {
            if !is_regular_non_reparse_file(&db) {
                return Ok(false);
            }
            if !may_exist(&db.with_extension("db-wal")) && !may_exist(&db.with_extension("db-journal")) {
                let Some(pin) = pin_regular_file(&db) else { return Ok(false) };
                _pin = Some(pin);
                // SQLite 可将零字节文件视为空库，不能据此撤销原资源凭证。
                sqlite_write_version(&db).ok_or("迁移目标数据库头异常，已保留资源清单")?;
                owned = open_immutable_database(&db)?;
            } else {
                owned = open_relocation_database(&db)?;
            }
            &owned
        };
        check_database(conn)?;
        if read_relocation_anchors(conn)?.instance.as_deref() != doc["pre_target_db_instance_id"].as_str() {
            return Ok(true);
        }
        refs = relocation_references(conn)?;
    } else if !assets.is_empty() && doc["mode"] == "merge" {
        return Ok(false);
    }
    let mut busy = Vec::new();
    for item in assets {
        let sub = item["sub"].as_str().ok_or(invalid)?;
        let name = item["name"].as_str().ok_or(invalid)?;
        let valid = match sub {
            "images" => is_managed_image_filename(name),
            "app_icons" => is_managed_app_icon_filename(name),
            _ => false,
        };
        if !valid {
            return Err(invalid.into());
        }
        if refs.contains(&name.to_ascii_lowercase()) {
            continue;
        }
        let dir = target.join(sub);
        ensure_dir_not_reparse(&dir, "目标资源子目录")?;
        let len = item["len"].as_u64().ok_or(invalid)?;
        let hash = unhex::<32>(item["sha256"].as_str().ok_or(invalid)?)?;
        if matches!(remove_verified_file_atomic(&dir.join(name), len, &hash), RemoveFileOutcome::TransientBusy) {
            busy.push(item.clone());
        }
    }
    let done = busy.is_empty();
    doc["copied_assets"] = serde_json::Value::Array(busy);
    for sub in ["images", "app_icons"] {
        let dir = target.join(sub);
        if !is_reparse_or_symlink(&dir)? {
            let _ = fs::remove_dir(dir);
        }
    }
    if doc["target_existed_before"].as_bool() == Some(false) {
        let _ = fs::remove_dir(target);
    }
    Ok(done)
}

fn finish_relocation_cleanup(
    bootstrap: &Path, doc: &mut serde_json::Value, marker: (u64, [u8; 32]),
    undo_assets: bool, active: Option<&Connection>,
) -> Result<(), String> {
    if let Some(name) = doc["stage_dir_name"].as_str() {
        let target = PathBuf::from(doc["target_root"].as_str().ok_or("迁移目标路径无效")?);
        if !target.is_absolute() || is_unc_like(&target) || name.contains(['/', '\\', ':']) {
            return Err("迁移暂存路径无效".into());
        }
        if !relocation_volume_matches(doc, &target) {
            return Ok(());
        }
        ensure_dir_not_reparse(&target, "迁移目标目录")?;
        let mut done = cleanup_relocation_stage_dir(&target.join(name))?;
        let count = doc["copied_assets"].as_array().map(Vec::len);
        if undo_assets {
            done &= cleanup_relocation_assets(&target, doc, active)?;
        }
        if !done {
            // 指针与策略已经裁决，重试清理时绝不再次恢复指针。
            if doc["phase"] != "cleanup_only" || count != doc["copied_assets"].as_array().map(Vec::len) {
                doc["phase"] = "cleanup_only".into();
                doc["undo_assets"] = undo_assets.into();
                write_relocation_document(bootstrap, doc, Some(marker))?;
            }
            return Ok(());
        }
    }
    clear_relocation_marker(bootstrap, marker.0, &marker.1)
}

// 迁移以目标库中的实例和事务双锚点为准，目录指针本身不代表提交。
struct RelocationJournal<'a> {
    bootstrap: &'a Path,
    target: &'a Path,
    config_dir: Option<&'a Path>,
    pre_target_db_instance_id: Option<String>,
    previous: PointerBytes,
    document: serde_json::Value,
    marker: Option<(u64, [u8; 32])>,
    policy_id: Option<String>,
    pointer_changed: bool,
}

impl<'a> RelocationJournal<'a> {
    fn new(bootstrap: &'a Path, target: &'a Path, config_dir: Option<&'a Path>, merge: bool) -> Result<Self, String> {
        let serial = volume_serial_for_existing_dir(target)
            .ok_or("无法读取目标存储卷身份标识，为保护移动设备数据安全已中止迁移")?;
        Ok(Self {
            bootstrap, target, config_dir, pre_target_db_instance_id: None,
            previous: previous_pointer_bytes(bootstrap)?,
            document: serde_json::json!({
                "v":1, "boot":normalize_local_key(bootstrap),
                "target_root":clean_local_path(target).to_string_lossy(),
                "target_volume_serial":serial,
                "mode":if merge { "merge" } else { "create" }, "had_pre_target_db":merge,
            }),
            marker: None, policy_id: None, pointer_changed: false,
        })
    }

    fn persist(&mut self) -> Result<(), String> {
        self.document["pre_target_db_instance_id"] = serde_json::json!(self.pre_target_db_instance_id);
        self.marker = Some(write_relocation_document(self.bootstrap, &self.document, self.marker)?);
        Ok(())
    }

    fn start_staging(
        &mut self, existed: bool, planned: &[VerifiedMigratedAsset],
    ) -> Result<PathBuf, String> {
        let mut assets = Vec::with_capacity(planned.len());
        for (_, dest, len, hash) in planned {
            let name = dest.file_name().and_then(|n| n.to_str()).ok_or("无效迁移资源名")?;
            let sub = dest.parent().and_then(Path::file_name).and_then(|n| n.to_str()).ok_or("无效迁移子目录")?;
            assets.push(serde_json::json!({"sub":sub, "name":name, "len":len, "sha256":hex(hash)}));
        }
        if !relocation_volume_matches(&self.document, self.target) {
            return Err("目标存储卷已变更或离线，已中止迁移".into());
        }
        // 目录尚为空。日志持久化后才允许写入快照或复制明文资源。
        let stage = TempDir::create(self.target)?;
        self.document["phase"] = "staging".into();
        self.document["stage_dir_name"] = serde_json::json!(stage.file_name().and_then(|n| n.to_str()));
        self.document["target_existed_before"] = existed.into();
        self.document["copied_assets"] = serde_json::Value::Array(assets);
        if let Err(e) = self.persist() {
            let _ = fs::remove_dir(&stage);
            return Err(e);
        }
        Ok(stage)
    }

    fn prepare(
        &mut self, db: &Connection,
        pending: Option<&std::collections::BTreeMap<String, String>>,
        authoritative: Option<&std::collections::BTreeMap<String, String>>,
        storage: &Storage,
    ) -> Result<Option<crate::secrets::MachinePolicyGuard>, String> {
        let instance = Storage::db_instance_id(db)?;
        let tx_id = hex(&random::<16>()?);
        db.execute(
            "INSERT INTO main.settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![RELOC_TX_ANCHOR_KEY, tx_id],
        ).map_err(error)?;
        if pending.is_some() && self.config_dir.is_some() {
            self.policy_id = Some(hex(&random::<16>()?));
        }
        self.document["phase"] = "committing".into();
        self.document["reloc_tx_id"] = tx_id.into();
        self.document["prev_pointer_b64_or_hex"] = serde_json::json!(self.previous.path.as_deref().map(hex));
        self.document["prev_volume_hex"] = serde_json::json!(self.previous.volume.as_deref().map(hex));
        self.document["target_db_instance_id"] = instance.clone().into();
        self.document["staged_policy_tx_id"] = serde_json::json!(self.policy_id);
        self.persist()?;

        let guard = if let (Some(cfg), Some(map), Some(id)) = (self.config_dir, pending, &self.policy_id) {
            Some(crate::secrets::save_authoritative_machine_policy_staged_with_id(
                cfg, map, &Storage::read_policy_anchor_from_conn(db), self.target, &instance,
                Some(storage.policy_untrusted.clone()), id.clone(),
            )?)
        } else {
            None
        };
        if let Some(map) = authoritative.or(pending) {
            write_machine_policy_to_conn(db, map, guard.as_ref())?;
        }
        Ok(guard)
    }

    fn write_pointer(&mut self) -> Result<(), String> {
        if previous_pointer_bytes(self.bootstrap)? != self.previous {
            return Err("迁移期间引导文件已变更，已中止切换".into());
        }
        // 第二份文件写入和即时补偿都失败时，仍须保留日志以便恢复。
        self.pointer_changed = true;
        write_journal_pointer(self.bootstrap, self.target, &self.document)
    }

    fn finish(mut self) -> Result<(), String> {
        // 提交后即使清理失败也只能前滚。
        if let Some((len, hash)) = self.marker.take() {
            finish_relocation_cleanup(self.bootstrap, &mut self.document, (len, hash), false, None)?;
        }
        Ok(())
    }

    fn rollback(&mut self) -> Result<(), String> {
        self.rollback_with_conn(None)
    }

    fn rollback_with_conn(&mut self, active: Option<&Connection>) -> Result<(), String> {
        let Some((len, hash)) = self.marker.take() else { return Ok(()) };
        if self.pointer_changed {
            restore_pointer_bytes(self.bootstrap, &self.previous)?;
        }
        if let (Some(cfg), Some(id)) = (self.config_dir, &self.policy_id) {
            crate::secrets::discard_uncommitted_staged_policy_if_tx_matches(cfg, id)?;
        }
        finish_relocation_cleanup(self.bootstrap, &mut self.document, (len, hash), true, active)
    }
}

impl Drop for RelocationJournal<'_> {
    fn drop(&mut self) {
        if self.rollback().is_err() {
            crate::diagnostics::event("backup", "relocation", "recovery_pending", 1);
        }
    }
}

#[derive(Default)]
struct RelocationAnchors {
    instance: Option<String>,
    transaction: Option<String>,
}

fn read_relocation_anchors(conn: &Connection) -> Result<RelocationAnchors, String> {
    let has_settings: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='settings')", [], |r| r.get(0),
    ).map_err(error)?;
    if !has_settings {
        return Ok(RelocationAnchors::default());
    }
    conn.query_row(
        "SELECT (SELECT value FROM settings WHERE key=?1), (SELECT value FROM settings WHERE key=?2)",
        params![crate::secrets::POLICY_DB_INSTANCE_KEY, RELOC_TX_ANCHOR_KEY],
        |r| Ok(RelocationAnchors { instance: r.get(0)?, transaction: r.get(1)? }),
    ).map_err(error)
}

fn relocation_target_anchors(db: &Path, active: Option<&Connection>) -> Result<Option<RelocationAnchors>, String> {
    if let Some(conn) = active.filter(|c| c.path().is_some_and(|p| same_local_path(Path::new(p), db))) {
        check_database(conn)?;
        return read_relocation_anchors(conn).map(Some);
    }
    if !may_exist(db) {
        return Ok(None);
    }
    let conn = open_relocation_database(db)?;
    check_database(&conn)?;
    read_relocation_anchors(&conn).map(Some)
}

fn open_relocation_database(db: &Path) -> Result<Connection, String> {
    sqlite_write_version(db).ok_or("迁移目标数据库异常，已保留恢复日志")?;
    let wal = db.with_extension("db-wal");
    let journal = db.with_extension("db-journal");
    let shm = db.with_extension("db-shm");
    for sidecar in [&wal, &shm, &journal] {
        if may_exist(sidecar) && !is_regular_non_reparse_file(sidecar) {
            return Err("迁移目标数据库附属日志异常".into());
        }
    }
    let conn = if may_exist(&wal) || may_exist(&journal) {
        // 热回滚日志需要 SQLite 恢复，只允许打开已有主库，禁止创建空库。
        let flags = if !may_exist(&journal) && may_exist(&shm) {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
        };
        let conn = Connection::open_with_flags(db, flags).map_err(error)?;
        conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true).map_err(error)?;
        conn.busy_timeout(std::time::Duration::from_millis(1500)).map_err(error)?;
        if flags == rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE {
            conn.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT; PRAGMA query_only=ON;").map_err(error)?;
        } else {
            conn.execute_batch("PRAGMA locking_mode=EXCLUSIVE; PRAGMA query_only=ON;").map_err(error)?;
        }
        conn
    } else {
        open_immutable_database(db)?
    };
    Ok(conn)
}

// 只核对迁移时的策略事务，不干预后来独立预写的策略。
fn relocation_policy_pending(config_dir: &Path, expected: &str) -> Result<bool, String> {
    ensure_dir_not_reparse(config_dir, "安全配置目录")?;
    let path = config_dir.join("machine_policy.staged.dpapi");
    if !may_exist(&path) {
        return Ok(false);
    }
    if !is_regular_non_reparse_file(&path) {
        return Err("安全策略预写日志路径异常".into());
    }
    let plain = crate::secrets::dpapi_open_local_receipt(&fs::read(path).map_err(error)?)?;
    let policy: serde_json::Value = serde_json::from_slice(&plain).map_err(error)?;
    let tx = policy["tx_id"].as_str().filter(|s| !s.is_empty() && policy["version"] == 1)
        .ok_or("安全策略预写日志无效")?;
    Ok(tx == expected)
}

#[derive(PartialEq, Eq)]
enum RelocationPass {
    Strict,
    Startup,
    CleanupOnly,
}

pub fn reconcile_pending_relocation(bootstrap: &Path, config_dir: Option<&Path>) -> Result<(), String> {
    reconcile_relocation_with_conn(bootstrap, config_dir, None, RelocationPass::Strict)
}

pub fn reconcile_pending_relocation_for_startup(
    bootstrap: &Path, config_dir: Option<&Path>,
) -> Result<(), String> {
    reconcile_relocation_with_conn(bootstrap, config_dir, None, RelocationPass::Startup)
}

pub fn sweep_deferred_relocation_if_any(bootstrap: &Path, config_dir: Option<&Path>) {
    let _ = reconcile_relocation_with_conn(bootstrap, config_dir, None, RelocationPass::CleanupOnly);
}

fn reconcile_relocation_with_conn(
    bootstrap: &Path, config_dir: Option<&Path>, active: Option<&Connection>, pass: RelocationPass,
) -> Result<(), String> {
    if !relocation_pending(bootstrap) {
        return Ok(());
    }
    // 阶段检查和清理共用同一份已认证日志，定时任务绝不裁决提交状态。
    let (mut doc, hash, len) = read_relocation_document(bootstrap)?;
    let cleanup = relocation_needs_only_cleanup(&doc);
    if pass == RelocationPass::CleanupOnly && !cleanup {
        return Ok(());
    }
    let marker = (len, hash);
    let result = reconcile_relocation_document(bootstrap, config_dir, active, &mut doc, marker);
    if pass == RelocationPass::Startup && cleanup && result.is_err() {
        crate::diagnostics::event("backup", "relocation", "deferred_cleanup_err", 1);
        if doc["phase"] == "staging" {
            doc["phase"] = "cleanup_only".into();
            doc["undo_assets"] = true.into();
            let _ = write_relocation_document(bootstrap, &doc, Some(marker));
        }
        return Ok(());
    }
    result
}

fn reconcile_relocation_document(
    bootstrap: &Path, config_dir: Option<&Path>, active: Option<&Connection>,
    doc: &mut serde_json::Value, marker: (u64, [u8; 32]),
) -> Result<(), String> {
    let invalid = "目录迁移日志无效，已保留现场";
    let target = Path::new(doc["target_root"].as_str().ok_or(invalid)?);
    if !target.exists() && !target.parent().is_some_and(Path::exists) {
        // 移动盘离线，不能以临时库或不可访问的路径裁决。
        return Ok(());
    }
    if !relocation_volume_matches(doc, target) {
        return Ok(());
    }
    ensure_dir_not_reparse(target, "迁移目标目录")?;
    match doc.get("phase") {
        Some(phase) if phase == "staging" || phase == "cleanup_only" => {
            let undo = phase == "staging" || doc["undo_assets"].as_bool().ok_or(invalid)?;
            return finish_relocation_cleanup(bootstrap, doc, marker, undo, active);
        }
        Some(phase) if phase != "committing" => return Err(invalid.into()),
        _ => {}
    }
    let id = |key: &str| doc[key].as_str().filter(|s| is_hex_len(s, 32)).ok_or(invalid);
    let instance = id("target_db_instance_id")?;
    let tx_id = id("reloc_tx_id")?;
    let merge = doc["mode"] == "merge";
    if doc.get("had_pre_target_db").is_some_and(|b| b.as_bool() != Some(merge)) {
        return Err(invalid.into());
    }
    let current = relocation_target_anchors(&target.join("litepaste.db"), active)?;
    let committed = current.as_ref().is_some_and(|a| {
        a.instance.as_deref() == Some(instance) && a.transaction.as_deref() == Some(tx_id)
    });
    // 旧版日志没有切换前的实例证明，不能把任意不匹配的库判定为未提交。
    let uncommitted = match &current {
        None => !merge,
        Some(a) if merge && a.transaction.as_deref() != Some(tx_id) => {
            match doc.get("pre_target_db_instance_id") {
                Some(serde_json::Value::Null) => a.instance.is_none(),
                Some(serde_json::Value::String(pre)) if is_hex_len(pre, 32) => a.instance.as_ref() == Some(pre),
                None => false,
                _ => return Err(invalid.into()),
            }
        }
        _ => false,
    };
    if committed {
        ensure_managed_root_marker(target)?;
        write_journal_pointer(bootstrap, target, doc)?;
    } else if uncommitted {
        let previous = PointerBytes {
            path: decode_pointer_bytes(doc.get("prev_pointer_b64_or_hex").ok_or(invalid)?)?,
            volume: decode_pointer_bytes(&doc["prev_volume_hex"])?,
        };
        restore_pointer_bytes(bootstrap, &previous)?;
        if !doc["staged_policy_tx_id"].is_null() {
            let cfg = config_dir.ok_or("缺少安全策略目录，已保留迁移日志")?;
            crate::secrets::discard_uncommitted_staged_policy_if_tx_matches(cfg, id("staged_policy_tx_id")?)?;
        }
    } else {
        // 已覆盖或外部替换的数据库不能回退指针，只有当前目录及策略状态明确时才撤销旧日志。
        let configured = crate::storage::configured_root(bootstrap).map_err(error)?
            .unwrap_or_else(|| bootstrap.to_path_buf());
        let policy_pending = !doc["staged_policy_tx_id"].is_null()
            && relocation_policy_pending(
                config_dir.ok_or("缺少安全策略目录，已保留迁移日志")?,
                id("staged_policy_tx_id")?,
            )?;
        if current.is_none() || !same_local_path(&configured, target) || policy_pending {
            return Err("无法确认迁移目标实例或安全策略状态，已保留现有目录指针及恢复日志".into());
        }
    }
    finish_relocation_cleanup(bootstrap, doc, marker, uncommitted, active)
}

fn merge_incoming(tx: &Connection, effective: &Path, config_dir: Option<&Path>) -> Result<bool, String> {
    // P0-03: 双重防线校验任何同 hash 记录的 kind 与正文/图像尺寸一致性，绝不允许不一致的外部记录静默吞掉源库内容
    let content_conflict: bool = tx
        .query_row(
            "SELECT EXISTS(
                SELECT 1
                FROM incoming.clips ic
                JOIN clips tc ON tc.hash = ic.hash
                WHERE ic.deleted_at != 1
                  AND (ic.kind != tc.kind
                    OR (ic.kind IN ('text', 'files') AND ic.content != tc.content)
                    OR (ic.kind = 'image' AND (ic.width != tc.width OR ic.height != tc.height)))
            )",
            [],
            |r| r.get(0),
        )
        .map_err(error)?;
    if content_conflict {
        return Err("目标目录数据库存在同哈希但内容不一致的冲突记录，为保护原数据已中止合并".into());
    }
    // P1-02: 针对实际发生同哈希冲突的图片集合，进一步比对双方文件字节或像素重算哈希，防止同尺寸但图像内容不同的记录被错误合并丢失原图
    let colliding_images: Vec<(String, String, String)> = {
        let mut istmt = tx
            .prepare(
                "SELECT ic.hash, ic.image_path, tc.image_path
                 FROM incoming.clips ic
                 JOIN clips tc ON tc.hash = ic.hash
                 WHERE ic.deleted_at != 1
                   AND ic.kind = 'image'
                   AND tc.kind = 'image'",
            )
            .map_err(error)?;
        let rows = istmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(error)?
    };
    if !colliding_images.is_empty() {
        let eco_roots = Storage::known_local_ecopaste_roots(config_dir);
        let resolve = |raw: &str| {
            resolve_trusted_relocate_image_path(raw, effective, &eco_roots)
                .ok_or("同哈希图片路径不受信任或文件缺失，已中止合并")
        };
        for (h, ip, tp) in colliding_images {
            let incoming = resolve(&ip)?;
            let target = resolve(&tp)?;
            if !same_image_payload_for_hash(&incoming, &target, &h) {
                return Err("目标目录数据库存在同哈希同尺寸但图像内容不同的冲突图片记录，为防止原图丢失已中止合并".into());
            }
        }
    }
    // P0-09: 检测是否存在同哈希文本但双库拥有非空且内容不同的富文本载荷（若存在则合并后保留旧库文件以防格式丢失）
    let rich_diff: bool = tx
        .query_row(
            "SELECT EXISTS(
                SELECT 1
                FROM incoming.clip_payloads ip
                JOIN incoming.clips ic ON ic.id = ip.clip_id
                JOIN clips tc ON tc.hash = ic.hash
                JOIN clip_payloads tp ON tp.clip_id = tc.id
                WHERE ic.deleted_at != 1
                  AND ((length(ip.html_blob) > 0 AND length(tp.html_blob) > 0 AND ip.html_blob != tp.html_blob)
                    OR (length(ip.rtf_blob) > 0 AND length(tp.rtf_blob) > 0 AND ip.rtf_blob != tp.rtf_blob))
            )",
            [],
            |r| r.get(0),
        )
        .map_err(error)?;
    let expected_total_hashes: i64 = tx.query_row(
        "SELECT count(*) FROM (SELECT hash FROM main.clips UNION
         SELECT hash FROM incoming.clips WHERE deleted_at != 1)", [], |r| r.get(0),
    ).map_err(error)?;
    // P1-03: 备注与 OCR 仅对完整相等或按结构化分隔符完整命中整个独立分段的条目去重，绝不用裸子串 instr 吞掉“批准/未批准”或“100/1000”
    tx.execute_batch(
        "INSERT INTO main.groups(name,sort_order,created_at,eco_id)
         SELECT name,sort_order,created_at,COALESCE(eco_id,'') FROM incoming.groups WHERE true
         ON CONFLICT(name) DO UPDATE SET eco_id=excluded.eco_id
           WHERE groups.eco_id='' AND excluded.eco_id!='';
         INSERT INTO clips(kind,content,preview,ocr_text,note,sub_kind,source_exe,deleted_at,hash,image_path,thumb_path,width,height,char_count,source_app,pinned,created_at,updated_at,top_pinned,group_id,use_count,rich_flags,is_sensitive,hash_ver)
         SELECT c.kind,c.content,c.preview,c.ocr_text,c.note,c.sub_kind,c.source_exe,c.deleted_at,c.hash,c.image_path,c.thumb_path,c.width,c.height,c.char_count,c.source_app,c.pinned,c.created_at,c.updated_at,c.top_pinned,COALESCE(g.id,0),c.use_count,c.rich_flags,c.is_sensitive,c.hash_ver
         FROM incoming.clips c
         LEFT JOIN incoming.groups ig ON ig.id=c.group_id
         LEFT JOIN groups g ON g.name=ig.name
         WHERE c.deleted_at != 1
         ON CONFLICT(hash) DO UPDATE SET
           pinned=MAX(COALESCE(clips.pinned,0),COALESCE(excluded.pinned,0)),
           top_pinned=MAX(COALESCE(clips.top_pinned,0),COALESCE(excluded.top_pinned,0)),
           use_count=MAX(COALESCE(clips.use_count,0),COALESCE(excluded.use_count,0)),
           note=CASE
             WHEN trim(clips.note)='' THEN excluded.note
             WHEN trim(excluded.note)='' OR trim(clips.note)=trim(excluded.note) THEN clips.note
             WHEN instr(' | ' || trim(clips.note) || ' | ', ' | ' || trim(excluded.note) || ' | ') > 0 THEN clips.note
             WHEN instr(' | ' || trim(excluded.note) || ' | ', ' | ' || trim(clips.note) || ' | ') > 0 THEN excluded.note
             WHEN excluded.updated_at > clips.updated_at THEN trim(excluded.note) || ' | ' || trim(clips.note)
             ELSE trim(clips.note) || ' | ' || trim(excluded.note)
           END,
           ocr_text=CASE
             WHEN trim(clips.ocr_text)='' THEN excluded.ocr_text
             WHEN trim(excluded.ocr_text)='' OR trim(clips.ocr_text)=trim(excluded.ocr_text) THEN clips.ocr_text
             WHEN instr(char(10) || trim(clips.ocr_text) || char(10), char(10) || trim(excluded.ocr_text) || char(10)) > 0 THEN clips.ocr_text
             WHEN instr(char(10) || trim(excluded.ocr_text) || char(10), char(10) || trim(clips.ocr_text) || char(10)) > 0 THEN excluded.ocr_text
             ELSE trim(clips.ocr_text) || char(10) || trim(excluded.ocr_text)
           END,
           rich_flags=COALESCE(clips.rich_flags,0) | COALESCE(excluded.rich_flags,0),
           is_sensitive=MAX(COALESCE(clips.is_sensitive,0),COALESCE(excluded.is_sensitive,0)),
           hash_ver=CASE WHEN clips.kind='files' AND excluded.hash_ver=2 THEN 2 ELSE clips.hash_ver END,
           image_path=CASE WHEN clips.image_path='' AND excluded.image_path!='' THEN excluded.image_path ELSE clips.image_path END,
           thumb_path=CASE WHEN clips.thumb_path='' AND excluded.thumb_path!='' THEN excluded.thumb_path ELSE clips.thumb_path END,
           content=CASE WHEN clips.kind='image' AND clips.image_path='' AND excluded.image_path!='' THEN excluded.image_path ELSE clips.content END,
           group_id=CASE WHEN clips.group_id=0 THEN excluded.group_id ELSE clips.group_id END,
           deleted_at=CASE WHEN COALESCE(clips.deleted_at,0)=1 OR COALESCE(excluded.deleted_at,0)=1 THEN 1
                           ELSE MIN(COALESCE(clips.deleted_at,0),COALESCE(excluded.deleted_at,0)) END,
           updated_at=MAX(COALESCE(clips.updated_at,0),COALESCE(excluded.updated_at,0));
         INSERT INTO clip_payloads(clip_id,html_blob,rtf_blob)
         SELECT c.id,p.html_blob,p.rtf_blob
         FROM incoming.clip_payloads p
         JOIN incoming.clips old ON old.id=p.clip_id
         JOIN clips c ON c.hash=old.hash
         WHERE old.deleted_at != 1
         ON CONFLICT(clip_id) DO UPDATE SET
           html_blob=CASE WHEN length(clip_payloads.html_blob)=0 THEN excluded.html_blob ELSE clip_payloads.html_blob END,
           rtf_blob=CASE WHEN length(clip_payloads.rtf_blob)=0 THEN excluded.rtf_blob ELSE clip_payloads.rtf_blob END;",
    )
    .map_err(error)?;
    let complete: bool = tx.query_row(
        "SELECT (SELECT count(*) FROM main.clips)=?1
         AND NOT EXISTS(
            SELECT 1 FROM incoming.groups ig
            WHERE NOT EXISTS(SELECT 1 FROM main.groups g WHERE g.name=ig.name COLLATE BINARY))
         AND NOT EXISTS(
            SELECT 1 FROM incoming.clips ic
            LEFT JOIN main.clips tc ON tc.hash=ic.hash COLLATE BINARY
                AND typeof(tc.hash)='text' AND CAST(tc.hash AS BLOB)=CAST(ic.hash AS BLOB)
            LEFT JOIN incoming.groups ig ON ig.id=ic.group_id
            LEFT JOIN main.groups tg ON tg.id=tc.group_id
            LEFT JOIN incoming.clip_payloads ip ON ip.clip_id=ic.id
            LEFT JOIN main.clip_payloads tp ON tp.clip_id=tc.id
            WHERE ic.deleted_at != 1 AND (
                tc.id IS NULL OR typeof(tc.kind)!='text' OR CAST(tc.kind AS BLOB) IS NOT CAST(ic.kind AS BLOB)
                OR typeof(tc.deleted_at)!='integer' OR typeof(tc.pinned)!='integer'
                OR typeof(tc.top_pinned)!='integer' OR typeof(tc.is_sensitive)!='integer'
                OR (ic.deleted_at=0 AND tc.deleted_at NOT IN (0,1))
                OR tc.pinned<ic.pinned OR tc.top_pinned<ic.top_pinned OR tc.is_sensitive<ic.is_sensitive
                OR typeof(tc.content)!='text' OR typeof(tc.preview)!='text'
                OR typeof(tc.note)!='text' OR typeof(tc.ocr_text)!='text'
                OR (ic.kind IN ('text','files') AND (typeof(ic.content)!='text'
                    OR CAST(tc.content AS BLOB) IS NOT CAST(ic.content AS BLOB)))
                OR (ic.kind='image' AND (typeof(tc.width)!='integer' OR typeof(tc.height)!='integer'
                    OR tc.width IS NOT ic.width OR tc.height IS NOT ic.height))
                OR (ig.id IS NOT NULL AND (tc.group_id=0 OR tg.id IS NULL OR tg.name IS NOT ig.name COLLATE BINARY))
                OR (length(ip.html_blob)>0 AND (typeof(tp.html_blob)!='blob' OR length(tp.html_blob)=0))
                OR (length(ip.rtf_blob)>0 AND (typeof(tp.rtf_blob)!='blob' OR length(tp.rtf_blob)=0))))",
        [expected_total_hashes], |r| r.get(0),
    ).map_err(error)?;
    if !complete {
        return Err("合并完整性复核未通过，已自动回滚以防记录丢失".into());
    }
    // 批量写入完成后统一重建 FTS 和触发器。
    crate::storage::initialize_search_index(tx).map_err(error)?;
    Ok(rich_diff)
}

fn relocate_to_target(
    storage: &Storage,
    selected: &Path,
    bootstrap: &Path,
    config_dir: Option<&Path>,
    is_reset: bool,
) -> Result<RelocateReport, String> {
    change_root(storage, selected, bootstrap, config_dir, is_reset, DirectoryAction::Migrate)
}

#[derive(Clone, Copy, PartialEq)]
enum DirectoryAction { Migrate, Load, Initialize }

/// 只切换目录指针，保留原库和原资源；沿用迁移的目标校验、策略锚点和回滚日志。
pub fn switch_data_dir(storage: &Storage, target: &Path, existing: bool) -> Result<RelocateReport, String> {
    let action = if existing { DirectoryAction::Load } else { DirectoryAction::Initialize };
    change_root(storage, target, &storage.paths.bootstrap, storage.paths.config_dir.as_deref(), false, action)
}

fn change_root(
    storage: &Storage, selected: &Path, bootstrap: &Path, config_dir: Option<&Path>,
    is_reset: bool, action: DirectoryAction,
) -> Result<RelocateReport, String> {
    let migrate = action == DirectoryAction::Migrate;
    if !selected.is_absolute() {
        return Err("存储目录必须为本机绝对路径".into());
    }
    if is_unc_like(selected) {
        return Err("不支持将存储目录设为网络共享路径 (UNC)，请选择本机磁盘目录".into());
    }
    let _files = storage.file_gate.lock().map_err(error)?;
    reconcile_pending_relocation(bootstrap, config_dir)?;
    if relocation_pending(bootstrap) {
        return Err(pending_relocation_error(bootstrap));
    }
    let old_root = storage.data_dir();
    ensure_dir_not_reparse(&old_root, "当前存储目录")?;

    if !is_reset && same_local_path(selected, &old_root) && !storage.is_degraded_fallback() {
        if !migrate { return Err("所选目录已经是当前库".into()); }
        return Ok(RelocateReport {
            path: clean_local_path(&old_root),
            kind: RelocateKind::Unchanged,
            cleanup_incomplete: false,
            rich_conflict_preserved: false,
        });
    }

    let selected_is_bootstrap = same_local_path(selected, bootstrap);
    if selected.exists() && !is_drive_root(selected) {
        ensure_dir_not_reparse(selected, "所选目录")?;
    }
    let (raw_effective, auto_subfolder) = if is_reset || selected_is_bootstrap {
        (selected.to_path_buf(), false)
    } else if is_drive_root(selected) {
        (selected.join("LitePasteData"), true)
    } else if !selected.exists() {
        (selected.to_path_buf(), false)
    } else if selected.is_dir() {
        if is_regular_non_reparse_file(&selected.join("litepaste.db"))
            || is_dir_ready_for_direct_migrate(selected, false)?
        {
            (selected.to_path_buf(), false)
        } else {
            (selected.join("LitePasteData"), true)
        }
    } else {
        return Err("所选路径不是有效文件夹".into());
    };

    if same_local_path(&raw_effective, &old_root) && !storage.is_degraded_fallback() {
        return Ok(RelocateReport {
            path: clean_local_path(&old_root),
            kind: RelocateKind::Unchanged,
            cleanup_incomplete: false,
            rich_conflict_preserved: false,
        });
    }

    validate_relocate_destination(&raw_effective, &old_root, config_dir)?;

    let target_is_bootstrap = same_local_path(&raw_effective, bootstrap);
    if is_reparse_or_symlink(&raw_effective.join("litepaste.db"))? {
        return Err("目标数据库文件为符号链接或重解析点，已拒绝操作".into());
    }
    let existing_db = is_regular_non_reparse_file(&raw_effective.join("litepaste.db"));
    if !migrate && (auto_subfolder || existing_db != (action == DirectoryAction::Load)) {
        return Err(if existing_db || action == DirectoryAction::Initialize {
            "初始化新库需要空文件夹"
        } else {
            "该目录没有可加载的 LitePaste 数据库"
        }.into());
    }
    if action == DirectoryAction::Initialize && raw_effective.exists()
        && fs::read_dir(&raw_effective).map_err(error)?.next().is_some() {
        return Err("初始化新库需要空文件夹".into());
    }
    if !existing_db && !is_dir_ready_for_direct_migrate(&raw_effective, target_is_bootstrap)? {
        return Err(if auto_subfolder {
            format!(
                "子目录 {} 已存在且含非 LitePaste 文件，请直接选择新建的空文件夹",
                raw_effective.display()
            )
        } else {
            "所选目录非空且不含 LitePaste 数据库，请另选空目录".into()
        });
    }

    let target_existed_before = raw_effective.exists();
    fs::create_dir_all(&raw_effective).map_err(error)?;
    let effective = clean_local_path(&raw_effective.canonicalize().map_err(error)?);
    // 卷探测失败也要回收新建空目录。成功后让放置守卫先于日志回滚。
    let directory_guard = RelocateRollbackGuard::new(&effective, target_existed_before);
    let mut journal = RelocationJournal::new(bootstrap, &effective, config_dir, existing_db)?;
    let mut rollback = directory_guard;
    validate_relocate_destination(&effective, &old_root, config_dir)?;
    if !crate::storage::writable_root(&effective) {
        return Err("所选目录无写入权限或数据库文件被只读锁定".into());
    }

    let mut conn = storage.conn.lock().map_err(error)?;
    let was_degraded = storage.is_degraded_fallback();
    if existing_db {
        check_merge_source(&conn)?;
    }
    let reconnect = was_degraded && existing_db && config_dir.is_some();
    if storage.is_policy_untrusted() && !reconnect {
        return Err("本机安全配置文件损坏或校验异常，请先修复安全配置目录后再切换存储目录".into());
    }
    // 在同一把 file_gate + conn 锁内彻底清理墓碑，若有敏感截图正被占用无法擦除则立即中止迁移（绝不复制敏感孤立原图）
    if migrate {
        sweep_pending_orphan_assets(&conn, &old_root, true)?;
        sweep_tombstones_under_lock(&conn, &old_root, true)?;
    }
    let prepare_policy = |cfg: &Path, anchor: crate::secrets::PolicyAnchorState, source: &Connection| {
        let policy = crate::secrets::load_authoritative_machine_policy_with_anchor(cfg, &anchor)
            .inspect_err(|_| storage.policy_untrusted.store(true, Ordering::Release))?;
        match policy {
            crate::secrets::MachinePolicyLoad::Loaded(map) => Ok((Some(map), None)),
            crate::secrets::MachinePolicyLoad::NotInitialized => {
                if storage.is_policy_untrusted() {
                    return Err("无法恢复本机安全策略，请先修复安全配置目录".to_string());
                }
                let map = if !was_degraded || reconnect {
                    let mut map = extract_machine_policy_from_conn(source)?;
                    if was_degraded {
                        let _ = sanitize_legacy_custom_policy_map(Some(source), &mut map);
                    }
                    map
                } else {
                    Storage::machine_policy_map_from_settings(&crate::storage::AppSettings::default())
                };
                // 切换完成前只保留内存副本，不能让未安装的数据库产生预写日志。
                Ok((None, Some(map)))
            }
        }
    };
    let (mut auth_policy_opt, mut pending_bootstrap_policy) = if let Some(cfg) = config_dir.filter(|_| !reconnect) {
        prepare_policy(cfg, storage.policy_anchor(&conn), &conn)?
    } else {
        (None, None)
    };
    let _ = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
    });
    let fp_before = db_state_fingerprint(&conn)?;
    let full_digest_before = full_db_content_digest(&conn)?;

    let mut verified_assets = Vec::new();
    let mut preserve_old_db = false;
    let mut rich_conflict_preserved = false;
    let mut deferred_policy_guard = None;
    let target_conn = if existing_db {
        let lock_conn = open_exclusive_target(&effective.join("litepaste.db"), true)?;
        journal.pre_target_db_instance_id = read_relocation_anchors(&lock_conn)?.instance;
        Some(lock_conn)
    } else {
        None
    };
    reconcile_target_cleanup(&effective, target_conn.as_ref(), target_is_bootstrap)?;
    let mut planned = Vec::new();
    if migrate {
        let (ref_imgs, ref_icons) = collect_referenced_managed_names(&conn, &old_root)?;
        for (sub, images, refs) in [("images", true, &ref_imgs), ("app_icons", false, &ref_icons)] {
            plan_managed_subdir(&old_root, &effective, sub, images, refs, &mut planned, &mut verified_assets)?;
        }
    } else {
        for name in ["images", "app_icons"] {
            let sub = effective.join(name);
            fs::create_dir_all(&sub).map_err(error)?;
            ensure_dir_not_reparse(&sub, "目标资源目录")?;
        }
    }
    let stage_dir = journal.start_staging(target_existed_before, &planned)?;
    for (index, (source, target, len, hash)) in planned.iter().enumerate().rev() {
        ensure_dir_not_reparse(target.parent().ok_or("无效资源路径")?, "目标资源子目录")?;
        if !install_verified_asset(source, target, &stage_dir, *len, hash)? {
            // 同内容文件由其他程序先行创建，不列入回滚清单。
            journal.document["copied_assets"].as_array_mut().ok_or("迁移资源清单无效")?.remove(index);
            journal.persist()?;
        }
    }
    verified_assets.extend(planned);

    let next = if let Some(lock_conn) = target_conn {
        #[cfg(test)]
        tests::AFTER_MODE_B_COPY.with(|hook| {
            if let Some(run) = hook.take() {
                run(&effective);
            }
        });
        let source_snap = stage_dir.join("source.db");
        if migrate {
            conn.execute(
                "VACUUM INTO ?1",
                [source_snap.to_string_lossy().as_ref()],
            )
            .map_err(error)?;
            {
                let src_conn = Connection::open(&source_snap).map_err(error)?;
                check_merge_source(&src_conn)?;
                crate::storage::migrate_v03_schema(&src_conn).map_err(error)?;
                remap_migrated_db_paths(&src_conn, &old_root, &effective)?;
            }

            lock_conn.execute("ATTACH DATABASE ?1 AS incoming", [source_snap.to_string_lossy().as_ref()])
                .map_err(error)?;
        }
        let merge = (|| -> Result<bool, String> {
            let tx = lock_conn.unchecked_transaction().map_err(error)?;
            tx.execute_batch("CREATE TABLE IF NOT EXISTS main.settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);")
                .map_err(error)?;
            Storage::ensure_db_instance_id(&tx).map_err(error)?;
            let target_id = Storage::db_instance_id(&tx)?;
            if !is_hex_len(&target_id, 32) {
                return Err("目标数据库实例标识无效".into());
            }
            // 用本机定义替换外部同名触发器，升级、修复及索引重建都受同一事务保护。
            tx.execute_batch(
                "DROP TRIGGER IF EXISTS main.clips_ai;
                 DROP TRIGGER IF EXISTS main.clips_ad;
                 DROP TRIGGER IF EXISTS main.clips_au;
                 DROP TRIGGER IF EXISTS main.clips_payload_delete;",
            ).map_err(error)?;
            crate::storage::prepare_search_columns(&tx).map_err(error)?;
            crate::storage::migrate_v03_schema(&tx).map_err(error)?;
            crate::storage::migrate_v04_schema(&tx).map_err(error)?;
            crate::storage::migrate_v06_schema(&tx).map_err(error)?;
            sanitize_and_heal_external_target_db(&tx, &effective, config_dir)?;
            if let Some(cfg) = config_dir.filter(|_| reconnect) {
                let anchor = Storage::read_policy_anchor_from_conn(&tx).for_reconnect();
                (auth_policy_opt, pending_bootstrap_policy) = prepare_policy(cfg, anchor, &tx)?;
            }
            let rich_diff = if migrate {
                merge_incoming(&tx, &effective, config_dir)?
            } else {
                crate::storage::initialize_search_index(&tx).map_err(error)?;
                false
            };
            tx.execute_batch(
                "CREATE TABLE clean_settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO clean_settings SELECT key, value FROM main.settings;
                 DROP TABLE main.settings;
                 ALTER TABLE main.clean_settings RENAME TO settings;",
            ).map_err(error)?;
            if migrate && !was_degraded {
                // 保留目标库身份及事务锚点，不能从源库导入这两个内部键。
                let instance = crate::secrets::POLICY_DB_INSTANCE_KEY;
                let anchor = crate::secrets::POLICY_TX_ANCHOR_KEY;
                tx.execute("DELETE FROM settings WHERE key NOT IN (?1,?2)", [instance, anchor]).map_err(error)?;
                tx.execute(
                    "INSERT INTO settings SELECT key,value FROM incoming.settings WHERE key NOT IN (?1,?2,?3,?4,?5)",
                    params![instance, anchor, TRUSTED_DB_ID_KEY, MACHINE_SETTINGS_MAC_KEY, RELOC_TX_ANCHOR_KEY],
                ).map_err(error)?;
            } else {
                tx.execute("DELETE FROM settings WHERE key IN (?1,?2)",
                    [TRUSTED_DB_ID_KEY, MACHINE_SETTINGS_MAC_KEY]).map_err(error)?;
                if config_dir.is_none() {
                    let fallback = extract_machine_policy_from_conn(&conn)?;
                    write_machine_policy_to_conn(&tx, &fallback, None)?;
                }
            }
            if Storage::db_instance_id(&tx)? != target_id {
                return Err("合并期间目标数据库实例已变更".into());
            }
            deferred_policy_guard = journal.prepare(
                &tx, pending_bootstrap_policy.as_ref(), auth_policy_opt.as_ref(), storage,
            )?;
            check_database(&tx)?;
            ensure_managed_root_marker(&effective)?;
            #[cfg(test)]
            tests::BEFORE_TARGET_POINTER.with(|hook| {
                if let Some(run) = hook.take() {
                    run(&effective);
                }
            });
            journal.write_pointer()?;
            tx.commit().map_err(error)?;
            Ok(rich_diff)
        })();
        match merge {
            Ok(diff) => {
                preserve_old_db = diff;
                rich_conflict_preserved = diff;
            }
            Err(mut reason) => {
                let _ = lock_conn.execute_batch("DETACH DATABASE incoming");
                if let Some(mut guard) = deferred_policy_guard.take() {
                    if let Err(e) = guard.rollback() {
                        reason.push_str(&format!("；回滚安全策略失败：{e}"));
                    }
                }
                if let Err(e) = journal.rollback_with_conn(Some(&lock_conn)) {
                    reason.push_str(&format!("；迁移日志待恢复：{e}"));
                }
                let _ = lock_conn.execute_batch("PRAGMA locking_mode=NORMAL;");
                drop(lock_conn);
                return Err(rollback.rollback_now(reason));
            }
        }
        lock_conn
    } else {
        // 模式 A：空目录（或新建子目录）原子迁移
        let staged_db = stage_dir.join("migrated.db");
        if migrate {
            conn.execute(
                "VACUUM INTO ?1",
                [staged_db.to_string_lossy().as_ref()],
            )
            .map_err(error)?;
        }
        let staged_digest = {
            let staged_conn = Storage::open_connection(&staged_db).map_err(error)?;
            remap_migrated_db_paths(&staged_conn, &old_root, &effective)?;
            deferred_policy_guard = journal.prepare(
                &staged_conn, pending_bootstrap_policy.as_ref(), auth_policy_opt.as_ref(), storage,
            )?;
            checkpoint_for_relocation(&staged_conn)?;
            check_database(&staged_conn)?;
            full_db_content_digest(&staged_conn)?
        };
        let (staged_len, staged_hash) = sha256_file(&staged_db)?;
        journal.document["created_db"] = serde_json::json!({"len":staged_len,"sha256":hex(&staged_hash)});
        journal.persist()?;
        let dest_db = effective.join("litepaste.db");
        // P0-07: Mode A 使用禁止覆盖已有目标的原子移动，若迁移期间目标目录新出现数据库则立即安全回滚
        move_file_no_overwrite(&staged_db, &dest_db).map_err(|e| {
            format!("迁移期间目标目录出现了新数据库，为防止覆盖已中止迁移：{e}")
        })?;
        rollback.created_db = Some((dest_db.clone(), staged_len, staged_hash));
        #[cfg(test)]
        tests::AFTER_MODE_A_PLACEMENT.with(|hook| {
            if let Some(run) = hook.take() {
                run(&dest_db);
            }
        });
        if has_db_sidecars(&dest_db) {
            rollback.preserve_all_placed_target_artifacts();
            return Err("迁移期间目标数据库出现了外部日志，已保留目标库".into());
        }
        let placed = open_exclusive_target(&dest_db, false)?;
        if has_db_sidecars(&dest_db) || full_db_content_digest(&placed)? != staged_digest {
            rollback.preserve_all_placed_target_artifacts();
            return Err("迁移期间目标数据库被外部修改，已保留目标库".into());
        }
        crate::storage::register_search_functions(&placed).map_err(error)?;
        ensure_managed_root_marker(&effective)?;
        journal.write_pointer()?;
        placed
    };

    // 此时目录指针及数据库均已提交。运行参数设置失败也不能回滚已提交的资源。
    let activation = activate_relocated_connection(&next, existing_db && migrate);
    let journal_cleanup = journal.finish();
    rollback.commit();
    let policy_commit_err = deferred_policy_guard
        .take()
        .and_then(|mut pg| pg.commit().err());

    // P0-07: 先在原连接获取 EXCLUSIVE 排他锁并归并 WAL 转回 DELETE 模式，紧接着在释放句柄的瞬间将旧库原子重命名至受控隔离名并二次复核指纹，彻底消除资源遍历删除期间的外部写入竞争窗口
    let old_had_db = fs::symlink_metadata(old_root.join("litepaste.db")).is_ok();
    if migrate {
        let exclusive_ok = conn
            .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")
            .is_ok();
        let fp_after = db_state_fingerprint(&conn).ok();
        let ckpt_clean = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i64>(0))
            .is_ok_and(|busy| busy == 0);
        let delete_mode = conn
            .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get::<_, String>(0))
            .is_ok_and(|m| m.eq_ignore_ascii_case("delete"));
        if !exclusive_ok
            || fp_after != Some(fp_before)
            || !ckpt_clean
            || !delete_mode
            || (existing_db && check_merge_source(&conn).is_err())
            || full_db_content_digest(&conn).ok() != Some(full_digest_before)
        {
            preserve_old_db = true;
        }
    }
    *conn = next;
    *storage.root.write().map_err(error)? = effective.clone();
    if reconnect && policy_commit_err.is_none() {
        storage.policy_untrusted.store(false, Ordering::Release);
    }
    storage.clear_degraded_fallback();
    storage.generation.fetch_add(1, Ordering::AcqRel);
    drop(conn);
    if let Some(commit_err) = policy_commit_err {
        storage.policy_untrusted.store(true, Ordering::Release);
        crate::diagnostics::event("backup", "policy_commit", "untrusted", 1);
        return Err(format!(
            "存储目录已完成切换，但清理安全策略预写日志失败（已进入严格隐私保护模式）：{commit_err}"
        ));
    }

    journal_cleanup?;
    if let Err(e) = activation {
        return Err(format!("目录切换已提交，但数据库运行模式初始化失败，已保留旧库，请重启：{e}"));
    }

    if !migrate {
        return Ok(RelocateReport {
            path: effective,
            kind: if existing_db { RelocateKind::Loaded } else { RelocateKind::Initialized },
            cleanup_incomplete: false,
            rich_conflict_preserved: false,
        });
    }
    let mut retired_db = None;
    if !preserve_old_db && !same_local_path(&old_root, &effective) {
        let old_db = old_root.join("litepaste.db");
        if old_db.exists() {
            if is_reparse_or_symlink(&old_db).unwrap_or(true)
                || old_root.join("litepaste.db-wal").exists()
            {
                preserve_old_db = true;
            } else {
                let candidate_retired = old_root.join(format!(
                    ".litepaste-retired-{}-{}.db",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                match move_file_no_overwrite(&old_db, &candidate_retired) {
                    Ok(()) => {
                        let verified = if old_dir_has_live_db_files(&old_root) {
                            None
                        } else {
                            verify_retired_db(&candidate_retired, &full_digest_before)
                        };
                        if let Some((len, hash)) = verified {
                            retired_db = Some((candidate_retired, len, hash));
                        } else {
                            let _ = move_file_no_overwrite(&candidate_retired, &old_db);
                            preserve_old_db = true;
                        }
                    }
                    Err(_) => {
                        preserve_old_db = true;
                    }
                }
            }
        } else if old_had_db {
            preserve_old_db = true;
        }
    }

    let all_clean = purge_old_managed_data_dir(
        &old_root,
        &effective,
        bootstrap,
        &verified_assets,
        preserve_old_db,
        retired_db.as_ref().map(|(path, len, hash)| (path.as_path(), *len, *hash)),
    );
    let kind = if is_reset || target_is_bootstrap {
        RelocateKind::ResetToDefault {
            merged: existing_db,
        }
    } else if auto_subfolder {
        RelocateKind::CreatedSubfolder {
            merged: existing_db,
        }
    } else if existing_db {
        RelocateKind::MergedExisting
    } else {
        RelocateKind::Migrated
    };

    Ok(RelocateReport {
        path: effective,
        kind,
        cleanup_incomplete: !all_clean || relocation_pending(bootstrap),
        rich_conflict_preserved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn password(s:&str)->Zeroizing<String>{Zeroizing::new(s.into())}
    #[test]
    fn private_backup_stage_is_local_unique_and_scoped() {
        let first = private_stage().unwrap();
        let second = private_stage().unwrap();
        assert_ne!(first.0, second.0);
        assert_eq!(first.0.parent(), Some(std::env::temp_dir().as_path()));
        assert!(!is_reparse_or_symlink(&first.0).unwrap());
        let path = first.0.clone();
        fs::write(path.join("snapshot.db"), b"test").unwrap();
        drop(first);
        assert!(!path.exists());
        assert!(second.0.exists());
        assert!(validate_stage_parent(Path::new(r"\\server\share")).is_err());
    }

    #[test]
    fn restoring_legacy_masked_images_removes_only_the_cached_thumbnail() {
        let source = crate::storage::tests::fixture();
        let (id, _, _) = source.upsert_image(&[31, 32, 33, 255], None, 1, 1, "test").unwrap();
        let old_thumb = PathBuf::from(source.get_by_id(id).unwrap().unwrap().thumb_path);
        // 旧版本只写敏感位，不清理缩略图。
        source.conn.lock().unwrap().execute("UPDATE clips SET is_sensitive=1 WHERE id=?1", [id]).unwrap();
        let archive = source.data_dir().with_extension("zip");
        export(&source, &archive, password("")).unwrap();
        for mode in [RestoreMode::Merge, RestoreMode::Overwrite] {
            let target = crate::storage::tests::fixture();
            restore(&target, &archive, password(""), mode).unwrap();
            let row = target.query("all", "image", "", 1).unwrap().0.remove(0);
            assert!(row.is_sensitive && row.thumb_path.is_empty());
            assert!(Path::new(&row.image_path).is_file());
            assert!(!target.data_dir().join("images").join(old_thumb.file_name().unwrap()).exists());
            assert!(old_thumb.is_file());
        }
    }

    #[test]
    fn merge_preserves_tombstone_and_skips_erased_assets() {
        let store = crate::storage::tests::fixture();
        let (id, path, _) = store.upsert_image(&[21,22,23,255], None, 1, 1, "test").unwrap();
        store.update_ocr_text(id, "old OCR").unwrap();
        let archive = store.data_dir().with_extension("zip");
        export(&store, &archive, password("")).unwrap();
        let mut zip = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        for name in ["manifest.json", "db/litepaste.db"] {
            assert_eq!(zip.by_name(name).unwrap().compression(), zip::CompressionMethod::Deflated);
        }
        let image = format!("images/{}", path.file_name().unwrap().to_str().unwrap());
        assert_eq!(zip.by_name(&image).unwrap().compression(), zip::CompressionMethod::Stored);
        drop(zip);
        store.conn.lock().unwrap().execute("UPDATE clips SET deleted_at=1,is_sensitive=1,ocr_text='' WHERE id=?1", [id]).unwrap();
        fs::remove_file(&path).unwrap();
        restore(&store, &archive, password(""), RestoreMode::Merge).unwrap();
        assert!(!path.exists());
        assert!(store.get_by_id(id).unwrap().is_none());
        assert_eq!(store.conn.lock().unwrap().query_row("SELECT count(*) FROM clips WHERE deleted_at=1 AND ocr_text=''", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
    }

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
            relocate_at(&target,&new_root,&bootstrap).unwrap();assert!(same_local_path(&Storage::resolve_data_root(&bootstrap).unwrap(),&new_root));assert_eq!(clone.data_dir(),target.data_dir());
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
            assert!(target.resolve_image_source_path(file).is_none(),"导入归档中的外部文件引用禁止自动触发宿主机缩略图解码读取");
            assert!(target.ensure_thumb_for_item(file).is_none());
            let img=rows.iter().find(|row|row.kind=="image").unwrap();assert!(Path::new(&img.image_path).starts_with(target.data_dir().join("images")));assert_eq!(fs::read(&img.image_path).unwrap(),expected);assert_eq!(target.conn.lock().unwrap().query_row("SELECT hash_ver FROM clips WHERE id=?1",[img.id],|r|r.get::<_,i64>(0)).unwrap(),0);
        }
    }
    #[test]
    fn wrong_password_tamper_truncation_and_reordering_are_atomic() {
        let source=crate::storage::tests::fixture();let files=TempDir::new(source.data_dir().parent().unwrap()).unwrap();
        // 压缩后仍须有多个完整帧，才能验证删帧、调序和截断。
        let payload: Vec<u8> = (0..6500u32).flat_map(|i| Sha256::digest(i.to_le_bytes())).collect();
        source.upsert_text_full("payload","test","",Some(&payload),None,false).unwrap();let original=files.0.join("good.lpbackup");export(&source,&original,password("correct")).unwrap();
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
        let source_id = Storage::db_instance_id(&source.conn.lock().unwrap()).unwrap();
        let target_id = Storage::db_instance_id(&target.conn.lock().unwrap()).unwrap();
        assert_ne!(source_id, target_id);
        for key in MACHINE_KEYS {
            source.conn.lock().unwrap().execute("INSERT OR REPLACE INTO settings VALUES(?1,'foreign')",[key]).unwrap();
            if *key != "run_as_admin" {
                target.conn.lock().unwrap().execute("INSERT OR REPLACE INTO settings VALUES(?1,'local')",[key]).unwrap();
            }
        }
        source.upsert_text("transfer", "test").unwrap();
        export(&source, &archive, password("")).unwrap();
        restore(&target, &archive, password(""), RestoreMode::Merge).unwrap();
        assert_eq!(Storage::db_instance_id(&target.conn.lock().unwrap()).unwrap(), target_id);
        restore(&target, &archive, password(""), RestoreMode::Overwrite).unwrap();
        assert_eq!(target.total_count(), 1);
        let conn = target.conn.lock().unwrap();
        let restored_id = Storage::db_instance_id(&conn).unwrap();
        assert_ne!(restored_id, source_id);
        assert_ne!(restored_id, target_id);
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
    fn offline_policy_waits_for_the_committing_database() {
        use crate::secrets::{
            load_authoritative_machine_policy_with_anchor, save_authoritative_machine_policy,
            save_authoritative_machine_policy_staged, MachinePolicyLoad, PolicyAnchorState,
        };
        for reconnect in [false, true] {
            let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
            let cfg = sandbox.0.join("config");
            let boot = sandbox.0.join("boot");
            let usb = sandbox.0.join("usb");
            let staged = cfg.join("machine_policy.staged.dpapi");
            let old = std::collections::BTreeMap::from([("secret_policy".into(), "mask".into())]);
            let strict = std::collections::BTreeMap::from([
                ("secret_policy".into(), "skip".into()),
                ("excluded_apps".into(), "keepass.exe".into()),
            ]);
            save_authoritative_machine_policy(&cfg, &old).unwrap();
            let old_cipher = fs::read(cfg.join("machine_policy.dpapi")).unwrap();
            let open_offline = || {
                let mut fallback = Storage::open_at(sandbox.0.join("fallback")).unwrap();
                fallback.paths.config_dir = Some(cfg.clone());
                fallback.set_degraded_for_test(true);
                fallback
            };
            let offline = open_offline();
            assert_eq!(offline.load_settings().secret_policy, "off");
            assert!(!offline.is_policy_untrusted());
            drop(offline);

            {
                let custom = Storage::open_at(usb.clone()).unwrap();
                let conn = custom.conn.lock().unwrap();
                let guard = save_authoritative_machine_policy_staged(
                    &cfg, &strict, &Storage::read_policy_anchor_from_conn(&conn), &usb,
                    &Storage::db_instance_id(&conn).unwrap(), None,
                ).unwrap();
                write_machine_policy_to_conn(&conn, &strict, Some(&guard)).unwrap();
                std::mem::forget(guard);
            }
            let pending = fs::read(&staged).unwrap();
            // 同路径重建的新库没有资格裁决原库事务。
            let db = usb.join("litepaste.db");
            let original = usb.join("quarantined.db");
            fs::rename(&db, &original).unwrap();
            {
                let mut fresh = Storage::open_at(usb.clone()).unwrap();
                fresh.paths.config_dir = Some(cfg.clone());
                fresh.load_settings();
                assert!(fresh.is_policy_untrusted());
                assert_eq!(fs::read(&staged).unwrap(), pending);
            }
            fs::rename(&db, usb.join("fresh.db")).unwrap();
            fs::rename(original, db).unwrap();
            let empty = sandbox.0.join("empty");
            // 未调用 load_settings 时，迁移入口也不能信任回退库的空锚点。
            let direct = open_offline();
            assert!(relocate_to_target(&direct, &empty, &boot, Some(&cfg), false).is_err());
            assert!(direct.is_policy_untrusted());
            assert_eq!(fs::read(&staged).unwrap(), pending);
            drop(direct);

            let fallback = open_offline();
            let settings = fallback.load_settings();
            assert!(fallback.is_policy_untrusted());
            assert!(fallback.save_settings(&settings).is_err());
            assert!(relocate_to_target(&fallback, &empty, &boot, Some(&cfg), false).is_err());
            let other = sandbox.0.join("other");
            let foreign = Storage::open_at(other.clone()).unwrap();
            let (untrusted, _) = reconcile_startup_machine_policy(&foreign.conn.lock().unwrap(), &cfg, true);
            assert!(untrusted);
            drop(foreign);
            assert!(relocate_to_target(&fallback, &other, &boot, Some(&cfg), false).is_err());
            assert_eq!(fs::read(&staged).unwrap(), pending);
            assert_eq!(fs::read(cfg.join("machine_policy.dpapi")).unwrap(), old_cipher);

            let recovered = if reconnect {
                relocate_to_target(&fallback, &usb, &boot, Some(&cfg), false).unwrap();
                fallback
            } else {
                let mut reopened = Storage::open_at(usb).unwrap();
                reopened.paths.config_dir = Some(cfg.clone());
                reopened
            };
            let settings = recovered.load_settings();
            assert!(!recovered.is_policy_untrusted() && !recovered.is_degraded_fallback());
            assert_eq!(settings.secret_policy, "skip");
            assert_eq!(settings.excluded_apps, "keepass.exe");
            assert!(!staged.exists());
            assert!(matches!(
                load_authoritative_machine_policy_with_anchor(&cfg, &PolicyAnchorState::Unknown),
                Ok(MachinePolicyLoad::Loaded(map)) if map == strict
            ));
        }
    }

    #[test]
    fn cleanup_preserves_late_journal_and_replaced_image() {
        use std::os::windows::fs::OpenOptionsExt;

        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let root = sandbox.0.join("live");
        let store = Storage::open_at(root.clone()).unwrap();
        let (_, image, _) = store.upsert_image(&[12, 34, 56, 255], None, 1, 1, "Cam").unwrap();
        let previous = crate::storage::previous_dir(&root);
        let db = previous.join("litepaste.db");
        let marker = root.join(CLEANUP_PENDING);
        let images = previous.join("images");
        fs::create_dir_all(&images).unwrap();
        store.conn.lock().unwrap().execute("VACUUM INTO ?1", [db.to_string_lossy().as_ref()]).unwrap();
        let img = images.join(image.file_name().unwrap());
        fs::copy(&image, &img).unwrap();
        let aux = previous.join(".litepaste-managed-root");
        fs::write(&aux, b"LitePaste\n").unwrap();
        issue_cleanup_marker(&root, &previous).unwrap();
        let journal = previous.join("litepaste.db-journal");
        fs::write(&journal, b"late journal").unwrap();
        let installed = Storage::db_instance_id(&store.conn.lock().unwrap()).unwrap();
        assert!(build_sealed_cleanup_receipt(&previous, &root, &previous, &installed, false).is_err());
        retry_cleanup(&root, false);
        assert_eq!(fs::read(&journal).unwrap(), b"late journal");
        assert!(db.is_file() && img.is_file() && aux.is_file() && !marker.exists());

        fs::remove_file(journal).unwrap();
        issue_cleanup_marker(&root, &previous).unwrap();
        let hold = File::options().read(true).share_mode(1).open(&img).unwrap();
        retry_cleanup(&root, false);
        assert!(db.is_file() && img.is_file() && marker.is_file());
        drop(hold);
        let mut altered = fs::read(&img).unwrap();
        altered[0] ^= 1;
        fs::remove_file(&img).unwrap();
        fs::write(&img, &altered).unwrap();
        retry_cleanup(&root, false);
        assert_eq!(fs::read(&img).unwrap(), altered);
        assert!(db.is_file() && !marker.exists());

        issue_cleanup_marker(&root, &previous).unwrap();
        fs::write(&aux, b"OtherFile\n").unwrap();
        retry_cleanup(&root, false);
        assert_eq!(fs::read(&aux).unwrap(), b"OtherFile\n");
        assert!(db.is_file() && !marker.exists());
    }

    thread_local! {
        pub(super) static AFTER_OVERWRITE_SWAP: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
        pub(super) static BEFORE_TARGET_POINTER: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
        pub(super) static AFTER_MODE_A_PLACEMENT: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
        pub(super) static AFTER_MODE_B_COPY: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
    }

    #[test]
    fn mode_b_requires_capture_defaults_and_non_null_state() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        let id = source.upsert_text("visible", "Editor").unwrap();
        let (ddl, hash): (String, String) = {
            let conn = source.conn.lock().unwrap();
            conn.execute("UPDATE clips SET pinned=1,top_pinned=1,is_sensitive=1 WHERE id=?1", [id]).unwrap();
            conn.query_row(
                "SELECT (SELECT sql FROM sqlite_master WHERE name='clips'),hash FROM clips WHERE id=?1",
                [id], |r| Ok((r.get(0)?, r.get(1)?)),
            ).unwrap()
        };
        for field in ["ocr_text", "deleted_at", "pinned"] {
            let root = sandbox.0.join(field);
            fs::create_dir(&root).unwrap();
            let db = root.join("litepaste.db");
            let raw = Connection::open(&db).unwrap();
            let bad = if field == "ocr_text" {
                ddl.replace("ocr_text TEXT NOT NULL DEFAULT ''", "ocr_text TEXT NOT NULL")
            } else {
                ddl.replace(&format!("{field} INTEGER NOT NULL DEFAULT 0"), &format!("{field} INTEGER DEFAULT 0"))
            };
            assert_ne!(bad, ddl);
            raw.execute_batch(&bad).unwrap();
            if field != "ocr_text" {
                raw.execute(&format!(
                    "INSERT INTO clips(kind,content,preview,hash,created_at,updated_at,{field})
                     VALUES('text','visible','visible',?1,1,1,NULL)"
                ), [&hash]).unwrap();
            }
            drop(raw);
            let before = sha256_file(&db).unwrap();
            assert!(relocate_at(&source, &root, &boot).is_err());
            assert_eq!(sha256_file(&db).unwrap(), before);
        }
        let root = sandbox.0.join("valid");
        let target = Storage::open_at(root.clone()).unwrap();
        let other = target.upsert_text("visible", "Editor").unwrap();
        target.soft_delete(other).unwrap();
        drop(target);
        relocate_at(&source, &root, &boot).unwrap();
        assert_eq!(source.query("all", "", "", 10).unwrap().0[0].content, "visible");
        let protected: bool = source.conn.lock().unwrap().query_row(
            "SELECT deleted_at=0 AND pinned=1 AND top_pinned=1 AND is_sensitive=1 FROM clips WHERE hash=?1",
            [hash], |r| r.get(0),
        ).unwrap();
        assert!(protected);
        source.upsert_text("after merge", "Editor").unwrap();
        source.upsert_files(&[r"C:\sample.txt".into()], "Explorer").unwrap();
        source.create_group("after merge").unwrap();
    }

    #[test]
    fn mode_b_refuses_source_extension_columns_but_mode_a_preserves_them() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let old = sandbox.0.join("source");
        let target = sandbox.0.join("existing");
        let store = Storage::open_at(old.clone()).unwrap();
        store.upsert_text("keep", "Editor").unwrap();
        drop(Storage::open_at(target.clone()).unwrap());
        let before = {
            let conn = store.conn.lock().unwrap();
            conn.execute_batch(
                "ALTER TABLE clips ADD COLUMN custom_note TEXT NOT NULL DEFAULT 'secret';
                 UPDATE clips SET custom_note='private extension';",
            ).unwrap();
            full_db_content_digest(&conn).unwrap()
        };
        let err = relocate_at(&store, &target, &boot).unwrap_err();
        assert!(err.contains("扩展字段"), "{err}");
        assert!(old.join("litepaste.db").is_file());
        assert_eq!(full_db_content_digest(&store.conn.lock().unwrap()).unwrap(), before);

        relocate_at(&store, &sandbox.0.join("empty"), &boot).unwrap();
        let note: String = store.conn.lock().unwrap().query_row(
            "SELECT custom_note FROM clips WHERE content='keep'", [], |r| r.get(0),
        ).unwrap();
        assert_eq!(note, "private extension");
    }

    #[test]
    fn standalone_contentful_fts5_is_never_dropped_by_mode_b_or_search_init() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let target = sandbox.0.join("target");
        let store = Storage::open_at(sandbox.0.join("source")).unwrap();
        store.upsert_text("incoming", "Editor").unwrap();
        let other = Storage::open_at(target.clone()).unwrap();
        other.conn.lock().unwrap().execute_batch(
            "DROP TRIGGER clips_ai; DROP TRIGGER clips_ad; DROP TRIGGER clips_au;
             DROP TABLE clips_fts;
             CREATE VIRTUAL TABLE clips_fts USING fts5(payload);
             INSERT INTO clips_fts(payload) VALUES('precious standalone fts data');"
        ).unwrap();
        drop(other);

        let db = target.join("litepaste.db");
        let before = sha256_file(&db).unwrap();
        let err = relocate_at(&store, &target, &boot).unwrap_err();
        assert!(err.contains("未知业务表"), "{err}");
        assert_eq!(sha256_file(&db).unwrap(), before);
        let conn = Connection::open(&db).unwrap();
        let payload = || conn.query_row("SELECT payload FROM clips_fts", [], |r| r.get::<_, String>(0)).unwrap();
        assert_eq!(payload(), "precious standalone fts data");
        let err = crate::storage::initialize_search_index(&conn).unwrap_err();
        assert!(err.to_string().contains("拒绝重建索引"));
        assert_eq!(payload(), "precious standalone fts data");
    }

    #[test]
    fn mode_b_rebuilds_external_content_indexes_from_supported_versions() {
        for columns in ["content,ocr_text", "content,ocr_text,source_app", "content,ocr_text,source_app,note"] {
            let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
            let store = Storage::open_at(sandbox.0.join("source")).unwrap();
            store.upsert_text("incoming needle", "Editor").unwrap();
            let target = sandbox.0.join("target");
            let other = Storage::open_at(target.clone()).unwrap();
            other.upsert_text("existing needle", "Editor").unwrap();
            {
                let conn = other.conn.lock().unwrap();
                conn.execute_batch(&format!(
                    "DROP TRIGGER clips_ai; DROP TRIGGER clips_ad; DROP TRIGGER clips_au;
                     DROP TABLE clips_fts;
                     CREATE VIRTUAL TABLE clips_fts USING fts5({columns},
                         content = 'clips', content_rowid = 'id', tokenize='trigram');
                     INSERT INTO clips_fts(clips_fts) VALUES('rebuild');"
                )).unwrap();
                assert!(crate::storage::is_valid_litepaste_clips_fts(&conn).unwrap());
            }
            drop(other);
            relocate_at(&store, &target, &sandbox.0.join("boot")).unwrap();
            let conn = store.conn.lock().unwrap();
            assert!(crate::storage::search_complete(&conn).unwrap());
            let hits: i64 = conn.query_row(
                "SELECT count(*) FROM clips_fts WHERE clips_fts MATCH 'needle'", [], |r| r.get(0),
            ).unwrap();
            assert_eq!(hits, 2);
        }
    }

    #[test]
    fn staging_cleanup_io_or_corrupt_target_error_does_not_block_healthy_source_startup() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let cfg = sandbox.0.join("cfg");
        let old = sandbox.0.join("old");
        let target = sandbox.0.join("target");
        let source = Storage::open_at(old.clone()).unwrap();
        source.upsert_text("healthy", "Editor").unwrap();
        drop(source);
        write_or_clear_data_root_pointer(&boot, &old).unwrap();
        let other = Storage::open_at(target.clone()).unwrap();
        let mut journal = RelocationJournal::new(&boot, &target, Some(&cfg), true).unwrap();
        journal.pre_target_db_instance_id = Some(Storage::db_instance_id(&other.conn.lock().unwrap()).unwrap());
        drop(other);
        let name = format!("{}.png", "a".repeat(64));
        let src = old.join("images").join(&name);
        let dst = target.join("images").join(&name);
        fs::write(&src, b"image").unwrap();
        let (len, hash) = sha256_file(&src).unwrap();
        let stage = journal.start_staging(true, &[(src.clone(), dst.clone(), len, hash)]).unwrap();
        fs::write(stage.join("source.db"), b"snapshot").unwrap();
        assert!(install_verified_asset(&src, &dst, &stage, len, &hash).unwrap());
        std::mem::forget(journal);
        let db = target.join("litepaste.db");
        let saved = target.join("saved.db");
        fs::rename(&db, &saved).unwrap();
        fs::write(&db, b"corrupt").unwrap();

        reconcile_pending_relocation_for_startup(&boot, Some(&cfg)).unwrap();
        assert!(!stage.exists());
        assert!(dst.is_file() && relocation_pending(&boot));
        assert_eq!(read_relocation_document(&boot).unwrap().0["phase"], "cleanup_only");
        reconcile_pending_relocation_for_startup(&boot, Some(&cfg)).unwrap();
        let active = Storage::open_bootstrap(&boot).unwrap();
        assert!(!active.is_degraded_fallback());
        assert!(same_local_path(&active.data_dir(), &old));
        assert_eq!(active.total_count(), 1);
        fs::rename(&db, target.join("corrupt.db")).unwrap();
        fs::rename(saved, db).unwrap();
        sweep_deferred_relocation_if_any(&boot, Some(&cfg));
        assert!(src.is_file() && !dst.exists() && !relocation_pending(&boot));
    }

    struct ResetProbe;
    impl Drop for ResetProbe {
        fn drop(&mut self) {
            VOLUME_SERIAL_OVERRIDE.with(|probe| probe.set(None));
        }
    }

    #[test]
    fn completed_relocation_enters_degraded_fallback_when_same_drive_letter_mounts_different_volume() {
        fn assert_offline(boot: &Path) {
            let store = Storage::open_bootstrap(boot).unwrap();
            assert!(store.is_degraded_fallback());
            let temp = store.data_dir();
            drop(store);
            assert!(temp.starts_with(std::env::temp_dir()));
            assert!(temp.file_name().unwrap().to_string_lossy().starts_with("LitePaste-offline-fallback-"));
            fs::remove_dir_all(temp).unwrap();
        }

        let _reset = ResetProbe;
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let target = sandbox.0.join("usb");
        let original = sandbox.0.join("original");
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        source.upsert_text("original", "Editor").unwrap();
        VOLUME_SERIAL_OVERRIDE.with(|probe| probe.set(Some(|_| Some(0x1111_2222))));
        relocate_at(&source, &target, &boot).unwrap();
        drop(source);
        assert!(!relocation_pending(&boot));
        assert!(boot.join(DATA_ROOT_POINTER_FILE).is_file());
        assert!(boot.join(DATA_ROOT_VOLUME_FILE).is_file());

        fs::rename(&target, &original).unwrap();
        VOLUME_SERIAL_OVERRIDE.with(|probe| probe.set(Some(|_| Some(0x9999_8888))));
        // 即使另一块盘有可恢复的旧库，也不能在核对卷之前移动它。
        let previous = crate::storage::previous_dir(&target);
        fs::create_dir(&previous).unwrap();
        fs::write(previous.join("litepaste.db"), b"foreign backup").unwrap();
        assert_offline(&boot);
        assert!(!target.exists());
        assert!(previous.join("litepaste.db").is_file());
        fs::create_dir(&target).unwrap();
        assert_offline(&boot);
        assert!(fs::read_dir(&target).unwrap().next().is_none());

        let db = target.join("litepaste.db");
        Connection::open(&db).unwrap().execute_batch("CREATE TABLE notes(body TEXT);").unwrap();
        let before = sha256_file(&db).unwrap();
        assert_offline(&boot);
        assert_eq!(sha256_file(&db).unwrap(), before);
        assert_eq!(fs::read_dir(&target).unwrap().count(), 1);

        fs::rename(&target, sandbox.0.join("other")).unwrap();
        fs::rename(&original, &target).unwrap();
        VOLUME_SERIAL_OVERRIDE.with(|probe| probe.set(Some(|_| Some(0x1111_2222))));
        let active = Storage::open_bootstrap(&boot).unwrap();
        assert!(!active.is_degraded_fallback());
        assert!(same_local_path(&active.data_dir(), &target));
        assert_eq!(active.query("all", "text", "", 1).unwrap().0[0].content, "original");
    }

    #[test]
    fn relocation_aborts_before_staging_when_target_volume_serial_unavailable() {
        let _reset = ResetProbe;
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let cfg = sandbox.0.join("config");
        let old = sandbox.0.join("source");
        let source = Storage::open_at(old.clone()).unwrap();
        let (_, image, _) = source.upsert_image(&[1, 2, 3, 255], None, 1, 1, "Cam").unwrap();
        let image_hash = sha256_file(&image).unwrap();
        VOLUME_SERIAL_OVERRIDE.with(|probe| probe.set(Some(|_| None)));
        for existing in [false, true] {
            let target = sandbox.0.join(if existing { "merge" } else { "create" });
            let db = target.join("litepaste.db");
            let before = existing.then(|| {
                drop(Storage::open_at(target.clone()).unwrap());
                sha256_file(&db).unwrap()
            });
            let err = relocate_to_target(&source, &target, &boot, Some(&cfg), false).unwrap_err();
            assert!(err.contains("无法读取目标存储卷身份标识"), "{err}");
            assert!(!relocation_pending(&boot));
            assert!(!boot.join(DATA_ROOT_POINTER_FILE).exists());
            assert!(!boot.join(DATA_ROOT_VOLUME_FILE).exists());
            if let Some(hash) = before {
                assert_eq!(sha256_file(&db).unwrap(), hash);
                assert!(!target.join("images").join(image.file_name().unwrap()).exists());
                assert!(fs::read_dir(&target).unwrap().all(|e|
                    !e.unwrap().file_name().to_string_lossy().starts_with(".litepaste-stage-")));
            } else {
                assert!(!target.exists());
            }
            assert!(old.join("litepaste.db").is_file());
            assert_eq!(sha256_file(&image).unwrap(), image_hash);
            assert_eq!(source.total_count(), 1);
        }
    }

    #[test]
    fn volume_receipt_and_pointer_revert_together_on_replace_failure() {
        use std::os::windows::fs::OpenOptionsExt;
        let _reset = ResetProbe;
        VOLUME_SERIAL_OVERRIDE.with(|probe| probe.set(Some(|_| Some(42))));
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = &sandbox.0;
        let a = boot.join("a");
        let b = boot.join("b");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        let pointer = boot.join(DATA_ROOT_POINTER_FILE);
        let receipt = boot.join(DATA_ROOT_VOLUME_FILE);
        fs::write(&pointer, a.to_string_lossy().as_bytes()).unwrap();
        assert!(verify_configured_root_volume(boot, &a));
        assert!(relocation_volume_matches(&serde_json::json!({}), &a));
        for serial in [serde_json::Value::Null, serde_json::json!(0), serde_json::json!(4_294_967_296_u64)] {
            assert!(!relocation_volume_matches(&serde_json::json!({"target_volume_serial":serial}), &a));
        }
        write_or_clear_data_root_pointer(boot, &a).unwrap();
        assert!(verify_configured_root_volume(boot, &a));
        assert!(!verify_configured_root_volume(boot, &b));
        let before = fs::read(&receipt).unwrap();
        let hold = File::options().read(true).share_mode(1).open(&pointer).unwrap();
        assert!(write_or_clear_data_root_pointer(boot, &b).is_err());
        drop(hold);
        assert_eq!(fs::read(&receipt).unwrap(), before);
        assert!(same_local_path(&crate::storage::configured_root(boot).unwrap().unwrap(), &a));
        fs::write(&receipt, b"invalid").unwrap();
        assert!(Storage::resolve_data_root(boot).is_none());
        write_or_clear_data_root_pointer(boot, boot).unwrap();
        assert!(!pointer.exists() && !receipt.exists());
    }

    #[test]
    fn volume_serial_mismatch_preserves_staging_journal_across_drive_letter_reuse_and_sweeps_on_remount() {
        let _reset = ResetProbe;
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let cfg = sandbox.0.join("cfg");
        let active = Storage::open_at(boot.clone()).unwrap();
        let target = sandbox.0.join("target");
        let original = sandbox.0.join("original");
        fs::create_dir(&target).unwrap();
        VOLUME_SERIAL_OVERRIDE.with(|probe| probe.set(Some(|_| Some(0x1111_2222))));
        let mut journal = RelocationJournal::new(&boot, &target, Some(&cfg), false).unwrap();
        let stage = journal.start_staging(true, &[]).unwrap();
        fs::write(stage.join("migrated.db"), b"snapshot").unwrap();
        std::mem::forget(journal);
        let marker = boot.join(DATA_ROOT_PENDING_FILE);
        let sealed = fs::read(&marker).unwrap();
        assert_eq!(read_relocation_document(&boot).unwrap().0["target_volume_serial"].as_u64(), Some(0x1111_2222));

        fs::rename(&target, &original).unwrap();
        fs::create_dir(&target).unwrap();
        VOLUME_SERIAL_OVERRIDE.with(|probe| probe.set(Some(|_| Some(0x9999_8888))));
        reconcile_pending_relocation_for_startup(&boot, Some(&cfg)).unwrap();
        sweep_deferred_relocation_if_any(&boot, Some(&cfg));
        assert_eq!(fs::read(&marker).unwrap(), sealed);
        assert!(fs::read_dir(&target).unwrap().next().is_none());
        fs::rename(&target, sandbox.0.join("replacement")).unwrap();
        fs::rename(original, &target).unwrap();
        VOLUME_SERIAL_OVERRIDE.with(|probe| probe.set(Some(|_| None)));
        sweep_deferred_relocation_if_any(&boot, Some(&cfg));
        assert!(stage.join("migrated.db").is_file());
        assert_eq!(fs::read(&marker).unwrap(), sealed);

        VOLUME_SERIAL_OVERRIDE.with(|probe| probe.set(Some(|_| Some(0x1111_2222))));
        active.purge_expired_deleted(300_000, 200).unwrap();
        assert!(!stage.exists() && !marker.exists());
    }

    #[test]
    fn mode_b_rejects_ordinary_tables_named_like_fts_without_mutation() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        source.upsert_text("keep", "Editor").unwrap();
        assert!(!has_unknown_user_tables(&source.conn.lock().unwrap()).unwrap());
        for name in ["clips_fts", "clips_fts_data"] {
            let target = sandbox.0.join(name);
            let other = Storage::open_at(target.clone()).unwrap();
            other.conn.lock().unwrap().execute_batch(&format!(
                "DROP TRIGGER clips_ai; DROP TRIGGER clips_ad; DROP TRIGGER clips_au;
                 DROP TABLE clips_fts;
                 CREATE TABLE {name}(id INTEGER PRIMARY KEY, payload TEXT);
                 INSERT INTO {name} VALUES(1,'user data');"
            )).unwrap();
            drop(other);
            let db = target.join("litepaste.db");
            let before = sha256_file(&db).unwrap();
            let err = relocate_at(&source, &target, &sandbox.0.join("boot")).unwrap_err();
            assert!(err.contains("未知业务表"), "{err}");
            assert_eq!(sha256_file(&db).unwrap(), before);
            let ro = open_immutable_database(&db).unwrap();
            let value: String = ro.query_row(&format!("SELECT payload FROM {name}"), [], |r| r.get(0)).unwrap();
            assert_eq!(value, "user data");
        }
    }

    #[test]
    fn mode_b_reversed_payload_columns_preserve_html_and_rtf() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let target = sandbox.0.join("target");
        let store = Storage::open_at(sandbox.0.join("source")).unwrap();
        let other = Storage::open_at(target.clone()).unwrap();
        other.conn.lock().unwrap().execute_batch(
            "DROP TABLE clip_payloads;
             CREATE TABLE clip_payloads(clip_id INTEGER PRIMARY KEY,
                rtf_blob BLOB NOT NULL DEFAULT X'', html_blob BLOB NOT NULL DEFAULT X'');"
        ).unwrap();
        drop(other);
        let html = b"<b>HTML</b>";
        let rtf = br"{\rtf1}";
        store.upsert_text_full("incoming", "App", "", Some(html), Some(rtf), false).unwrap();
        relocate_at(&store, &target, &sandbox.0.join("boot")).unwrap();
        let incoming = store.query("all", "", "", 10).unwrap().0[0].id;
        let live = store.upsert_text_full("rich", "App", "", Some(html), Some(rtf), false).unwrap();
        for id in [incoming, live] {
            assert_eq!(store.get_rich_payload(id).unwrap(), (html.to_vec(), rtf.to_vec()));
        }
    }

    #[test]
    fn mode_b_upgrades_legacy_groups_and_only_fills_missing_eco_ids() {
        for legacy in [true, false] {
            let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
            let target = sandbox.0.join("target");
            let store = Storage::open_at(sandbox.0.join("source")).unwrap();
            store.conn.lock().unwrap().execute_batch(
                "INSERT INTO groups(name,eco_id,created_at) VALUES('shared','eco_g1',1),('new','eco_g2',2);"
            ).unwrap();
            let other = Storage::open_at(target.clone()).unwrap();
            if legacy {
                other.conn.lock().unwrap().execute_batch(
                    "DROP TABLE groups;
                     CREATE TABLE groups(id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE,
                        sort_order INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL);
                     INSERT INTO groups(name,created_at) VALUES('shared',1);"
                ).unwrap();
            } else {
                other.conn.lock().unwrap().execute(
                    "INSERT INTO groups(name,eco_id,created_at) VALUES('shared','local',1)", [],
                ).unwrap();
            }
            drop(other);
            relocate_at(&store, &target, &sandbox.0.join("boot")).unwrap();
            let conn = store.conn.lock().unwrap();
            let eco_id = |name: &str| conn.query_row(
                "SELECT eco_id FROM groups WHERE name=?1", [name], |r| r.get::<_, String>(0),
            ).unwrap();
            assert_eq!(eco_id("shared"), if legacy { "eco_g1" } else { "local" });
            assert_eq!(eco_id("new"), "eco_g2");
            conn.execute("INSERT INTO groups(name,eco_id,created_at) VALUES('import','eco_g3',3)", []).unwrap();
        }
    }

    #[test]
    fn offline_staging_keeps_source_live_and_resumes_cleanup_on_reconnect() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let cfg = sandbox.0.join("cfg");
        let old = sandbox.0.join("source");
        let drive = sandbox.0.join("drive");
        let offline = sandbox.0.join("unplugged");
        let target = drive.join("target");
        let source = Storage::open_at(old.clone()).unwrap();
        source.upsert_text("before", "Editor").unwrap();
        write_or_clear_data_root_pointer(&boot, &old).unwrap();
        drop(source);

        let name = format!("{}.png", "c".repeat(64));
        let src = old.join("images").join(&name);
        let dest = target.join("images").join(&name);
        fs::write(&src, b"copied").unwrap();
        let (len, hash) = sha256_file(&src).unwrap();
        let mut journal = RelocationJournal::new(&boot, &target, Some(&cfg), false).unwrap();
        let stage = journal.start_staging(false, &[(src.clone(), dest.clone(), len, hash)]).unwrap();
        fs::create_dir(target.join("images")).unwrap();
        fs::write(stage.join("migrated.db"), b"snapshot").unwrap();
        assert!(install_verified_asset(&src, &dest, &stage, len, &hash).unwrap());
        std::mem::forget(journal);
        let marker = boot.join(DATA_ROOT_PENDING_FILE);
        let sealed = fs::read(&marker).unwrap();
        fs::rename(&drive, &offline).unwrap();
        reconcile_pending_relocation(&boot, Some(&cfg)).unwrap();
        assert!(!relocation_blocks_startup(&boot));
        let active = Storage::open_bootstrap(&boot).unwrap();
        assert!(!active.is_degraded_fallback());
        assert!(same_local_path(&active.data_dir(), &old));
        active.upsert_text("after", "Editor").unwrap();
        active.save_settings(&active.load_settings()).unwrap();
        assert_eq!(active.total_count(), 2);
        let err = relocate_at(&active, &sandbox.0.join("another"), &boot).unwrap_err();
        assert!(err.contains("重新连接目标磁盘"), "{err}");
        assert_eq!(fs::read(&marker).unwrap(), sealed);

        fs::rename(&offline, &drive).unwrap();
        assert!(stage.is_dir() && dest.is_file());
        reconcile_pending_relocation(&boot, Some(&cfg)).unwrap();
        assert!(!stage.exists() && !dest.exists() && !marker.exists());
        assert!(src.is_file());
        assert!(same_local_path(&crate::storage::configured_root(&boot).unwrap().unwrap(), &old));
    }

    #[test]
    fn mode_b_rejects_extensions_on_either_side_without_retiring_source() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let old = sandbox.0.join("source");
        let store = Storage::open_at(old.clone()).unwrap();
        store.upsert_text("keep", "Editor").unwrap();
        let extension = "CREATE TABLE custom_ext(id INT); INSERT INTO custom_ext VALUES(42)";
        for on_source in [false, true] {
            let target = sandbox.0.join(if on_source { "plain" } else { "extended" });
            let other = Storage::open_at(target.clone()).unwrap();
            let extended = if on_source { &store } else { &other };
            extended.conn.lock().unwrap().execute_batch(extension).unwrap();
            drop(other);
            let db = target.join("litepaste.db");
            let before = sha256_file(&db).unwrap();
            let err = relocate_at(&store, &target, &boot).unwrap_err();
            assert!(err.contains(if on_source { "扩展字段/数据表" } else { "未知业务表" }), "{err}");
            assert_eq!(sha256_file(&db).unwrap(), before);
            assert!(old.join("litepaste.db").is_file());
            assert_eq!(store.total_count(), 1);
        }
        relocate_at(&store, &sandbox.0.join("empty"), &boot).unwrap();
        let id: i64 = store.conn.lock().unwrap().query_row("SELECT id FROM custom_ext", [], |r| r.get(0)).unwrap();
        assert_eq!(id, 42);
    }

    #[test]
    fn relocation_recovery_sweeps_stages_and_only_unreferenced_copies() {
        use std::os::windows::fs::OpenOptionsExt;
        for phase in ["staging", "rollback", "committed"] {
            let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
            let boot = sandbox.0.join("boot");
            let old = sandbox.0.join("old");
            let target = sandbox.0.join("target");
            let source = Storage::open_at(old.clone()).unwrap();
            let dest = Storage::open_at(target.clone()).unwrap();
            write_or_clear_data_root_pointer(&boot, &old).unwrap();
            let mut plan = Vec::new();
            for digit in ["a", "b", "c"] {
                let name = format!("{}.png", digit.repeat(64));
                let src = old.join("images").join(&name);
                fs::write(&src, digit).unwrap();
                let (len, hash) = sha256_file(&src).unwrap();
                plan.push((src, target.join("images").join(name), len, hash));
            }
            let mut journal = RelocationJournal::new(&boot, &target, None, true).unwrap();
            let conn = dest.conn.lock().unwrap();
            journal.pre_target_db_instance_id = Some(Storage::db_instance_id(&conn).unwrap());
            conn.execute(
                "INSERT INTO clips(kind,content,preview,hash,created_at,updated_at,image_path)
                 VALUES('image',?1,'','known',1,1,?1)", [plan[1].1.to_string_lossy().as_ref()],
            ).unwrap();
            let stage = journal.start_staging(true, &plan).unwrap();
            assert_eq!(read_relocation_document(&boot).unwrap().0["phase"], "staging");
            let snapshot = stage.join("source.db");
            fs::write(&snapshot, b"snapshot").unwrap();
            fs::write(stage.join("asset-1.tmp"), b"partial").unwrap();
            for (src, dst, len, hash) in &plan {
                assert!(install_verified_asset(src, dst, &stage, *len, hash).unwrap());
            }
            fs::write(&plan[2].1, b"replacement").unwrap();
            if phase != "staging" {
                let tx = conn.unchecked_transaction().unwrap();
                assert!(journal.prepare(&tx, None, None, &source).unwrap().is_none());
                journal.write_pointer().unwrap();
                if phase == "committed" {
                    tx.commit().unwrap();
                } else {
                    tx.rollback().unwrap();
                }
            }
            std::mem::forget(journal);
            drop(conn);
            drop(dest);
            drop(source);
            if phase == "rollback" {
                let held = File::options().read(true).share_mode(1).open(&snapshot).unwrap();
                let reader = File::options().read(true).share_mode(1).open(&plan[0].1).unwrap();
                reconcile_pending_relocation(&boot, None).unwrap();
                let retry = read_relocation_document(&boot).unwrap().0;
                assert_eq!(retry["phase"], "cleanup_only");
                assert_eq!(retry["copied_assets"].as_array().unwrap().len(), 1);
                assert!(snapshot.exists() && plan[0].1.exists());
                drop(reader);
                reconcile_pending_relocation(&boot, None).unwrap();
                assert!(!plan[0].1.exists() && snapshot.exists());
                let reopened = Storage::open_bootstrap(&boot).unwrap();
                assert!(same_local_path(&reopened.data_dir(), &old));
                drop(held);
            }
            reconcile_pending_relocation(&boot, None).unwrap();
            let expected = if phase == "committed" { &target } else { &old };
            assert!(same_local_path(&crate::storage::configured_root(&boot).unwrap().unwrap(), expected));
            assert!(!stage.exists() && !relocation_pending(&boot));
            assert_eq!(plan[0].1.exists(), phase == "committed");
            assert_eq!(fs::read(&plan[1].1).unwrap(), b"b");
            assert_eq!(fs::read(&plan[2].1).unwrap(), b"replacement");
        }
    }

    #[test]
    fn mixed_overwrite_sweeps_old_orphans_before_instance_switch() {
        use std::os::windows::fs::OpenOptionsExt;
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let root = sandbox.0.join("mixed");
        let store = Storage::open_at(root.clone()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        source.upsert_text("restored", "Editor").unwrap();
        let archive = sandbox.0.join("backup.zip");
        export(&source, &archive, password("")).unwrap();
        let personal = root.join("personal_notes.txt");
        fs::write(&personal, b"personal").unwrap();
        let instance = Storage::db_instance_id(&store.conn.lock().unwrap()).unwrap();
        let name = format!("{}.png", "d".repeat(64));
        let image = root.join("images").join(&name);
        fs::write(&image, b"orphan").unwrap();
        let (len, hash) = sha256_file(&image).unwrap();
        record_pending_orphan_assets(&root, &instance, &[&name], len, &hash).unwrap();
        let marker = root.join(ORPHAN_ASSETS_PENDING);
        for locked in [&image, &marker] {
            let held = File::options().read(true).share_mode(1).open(locked).unwrap();
            assert!(restore(&store, &archive, password(""), RestoreMode::Overwrite).is_err());
            assert_eq!(Storage::db_instance_id(&store.conn.lock().unwrap()).unwrap(), instance);
            assert!(marker.is_file());
            drop(held);
        }
        restore(&store, &archive, password(""), RestoreMode::Overwrite).unwrap();
        assert!(!marker.exists() && !image.exists());
        assert_ne!(Storage::db_instance_id(&store.conn.lock().unwrap()).unwrap(), instance);
        assert_eq!(fs::read(&personal).unwrap(), b"personal");
        relocate_at(&store, &sandbox.0.join("new"), &sandbox.0.join("boot")).unwrap();
        assert_eq!(store.query("all", "", "", 10).unwrap().0[0].content, "restored");
        assert_eq!(fs::read(personal).unwrap(), b"personal");
    }

    #[test]
    fn mode_b_rejects_non_text_affinity_and_preserves_leading_zero_strings() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        let boot = sandbox.0.join("boot");
        let values = ["00123", "1e20", "999999999999999999999"];
        for value in values {
            let id = source.upsert_text(value, "Editor").unwrap();
            source.conn.lock().unwrap().execute(
                "UPDATE clips SET note='00789',ocr_text='00456' WHERE id=?1", [id],
            ).unwrap();
        }
        let ddl: String = source.conn.lock().unwrap().query_row(
            "SELECT sql FROM sqlite_master WHERE name='clips'", [], |r| r.get(0),
        ).unwrap();
        for (field, ty) in [
            ("content", "INTEGER"), ("note", "INTEGER"), ("ocr_text", "INTEGER"),
            ("preview", "REAL"), ("source_app", "NUMERIC"), ("unknown", "TEXT"),
        ] {
            let root = sandbox.0.join(field);
            fs::create_dir(&root).unwrap();
            let db = root.join("litepaste.db");
            let bad = if field == "unknown" {
                ddl.replacen('(', "(unknown TEXT, ", 1)
            } else {
                ddl.replace(&format!("{field} TEXT"), &format!("{field} {ty}"))
            };
            assert_ne!(bad, ddl);
            Connection::open(&db).unwrap().execute_batch(&bad).unwrap();
            let before = sha256_file(&db).unwrap();
            assert!(relocate_at(&source, &root, &boot).is_err());
            assert_eq!(sha256_file(&db).unwrap(), before);
            assert_eq!(source.total_count(), 3);
        }

        let target = sandbox.0.join("valid");
        drop(Storage::open_at(target.clone()).unwrap());
        relocate_at(&source, &target, &boot).unwrap();
        let conn = source.conn.lock().unwrap();
        for value in values {
            let exact: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM clips WHERE typeof(content)='text'
                   AND CAST(content AS BLOB)=CAST(?1 AS BLOB)
                   AND typeof(note)='text' AND note='00789'
                   AND typeof(ocr_text)='text' AND ocr_text='00456')",
                [value], |r| r.get(0),
            ).unwrap();
            assert!(exact, "{value}");
        }
    }

    #[test]
    fn interrupted_temp_stage_file_is_tracked_and_swept_without_tempdir_leak() {
        use std::os::windows::fs::OpenOptionsExt;
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let root = sandbox.0.join("source");
        let store = Storage::open_at(root.clone()).unwrap();
        let instance = Storage::db_instance_id(&store.conn.lock().unwrap()).unwrap();
        let name = format!("{}.png", "a".repeat(64));
        let stage = format!("tmp_12_34_{name}");
        let images = root.join("images");
        let temp = images.join(&stage);
        let bytes = b"completed image before rename";
        assert!(!is_managed_image_filename(&stage));
        assert!(!is_managed_orphan_or_image_filename(&format!("tmp_x_1_{name}")));
        record_pending_orphan_assets(
            &root, &instance, &[&stage, &name], bytes.len() as u64, &Sha256::digest(bytes).into(),
        ).unwrap();
        write_tracked_image_stage(&temp, bytes).unwrap();
        assert_eq!(fs::read(&temp).unwrap(), bytes);
        assert!(!images.join(&name).exists());
        let id = store.upsert_text("test", "Editor").unwrap();
        store.conn.lock().unwrap().execute(
            "UPDATE clips SET thumb_path=?1 WHERE id=?2", params![temp.to_string_lossy(), id],
        ).unwrap();
        let hold = File::options().read(true).share_mode(1).open(&temp).unwrap();
        let err = relocate_at(&store, &sandbox.0.join("target"), &sandbox.0.join("boot")).unwrap_err();
        assert!(err.contains("待擦除未入库"), "{err}");
        assert_eq!(read_orphan_assets(&root).unwrap()[0].name, stage);
        drop(hold);
        sweep_pending_orphan_assets(&store.conn.lock().unwrap(), &root, true).unwrap();
        assert!(fs::read_dir(images).unwrap().next().is_none());
        assert!(!root.join(ORPHAN_ASSETS_PENDING).exists());
    }

    #[test]
    fn quarantined_rebuilt_db_never_deletes_committed_image_with_unrevoked_orphan_receipt() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let root = sandbox.0.join("source");
        let store = Storage::open_at(root.clone()).unwrap();
        let (_, image, _) = store.upsert_image(&[1, 2, 3, 255], None, 1, 1, "Cam").unwrap();
        let instance = Storage::db_instance_id(&store.conn.lock().unwrap()).unwrap();
        let name = image.file_name().unwrap().to_str().unwrap();
        let (len, hash) = sha256_file(&image).unwrap();
        record_pending_orphan_assets(&root, &instance, &[name], len, &hash).unwrap();
        let marker = root.join(ORPHAN_ASSETS_PENDING);
        let sealed = fs::read(&marker).unwrap();
        drop(store);
        fs::write(root.join("litepaste.db"), b"corrupt").unwrap();
        let rebuilt = Storage::open_at(root.clone()).unwrap();
        assert!(rebuilt.startup_warning().is_some());
        rebuilt.purge_expired_deleted(300_000, 200).unwrap();
        let conn = rebuilt.conn.lock().unwrap();
        assert_ne!(Storage::db_instance_id(&conn).unwrap(), instance);
        sweep_pending_orphan_assets(&conn, &root, false).unwrap();
        assert!(sweep_pending_orphan_assets(&conn, &root, true).unwrap_err().contains("归属未确认"));
        assert_eq!(sha256_file(&image).unwrap(), (len, hash));
        assert_eq!(fs::read(marker).unwrap(), sealed);
    }

    #[test]
    fn read_locked_orphan_marker_does_not_fail_startup_or_non_strict_purge() {
        use std::os::windows::fs::OpenOptionsExt;
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let root = sandbox.0.join("source");
        let store = Storage::open_at(root.clone()).unwrap();
        let instance = Storage::db_instance_id(&store.conn.lock().unwrap()).unwrap();
        let name = format!("{}.png", "a".repeat(64));
        record_pending_orphan_assets(&root, &instance, &[&name], 1, &[0; 32]).unwrap();
        drop(store);
        let marker = root.join(ORPHAN_ASSETS_PENDING);
        let hold = File::options().read(true).share_mode(1).open(&marker).unwrap();
        let reopened = Storage::open_at(root.clone()).unwrap();
        reopened.purge_expired_deleted(300_000, 200).unwrap();
        let target = sandbox.0.join("target");
        let boot = sandbox.0.join("boot");
        assert!(relocate_at(&reopened, &target, &boot).is_err());
        assert!(marker.exists());
        drop(hold);
        relocate_at(&reopened, &target, &boot).unwrap();
        assert!(!marker.exists());
    }

    #[test]
    fn locked_relocation_journal_blocks_overwrite_and_never_reverts_post_overwrite_root() {
        use std::os::windows::fs::OpenOptionsExt;
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let old = sandbox.0.join("old");
        let target = sandbox.0.join("destination");
        let source = Storage::open_at(old.clone()).unwrap();
        source.upsert_text("restore", "Editor").unwrap();
        let archive = sandbox.0.join("backup.zip");
        export(&source, &archive, password("")).unwrap();
        write_or_clear_data_root_pointer(&boot, &old).unwrap();
        let active = Storage::open_at(target.clone()).unwrap();
        active.upsert_text("current", "Editor").unwrap();
        let original = Storage::db_instance_id(&active.conn.lock().unwrap()).unwrap();
        let mut journal = RelocationJournal::new(&boot, &target, None, true).unwrap();
        journal.pre_target_db_instance_id = Some(original.clone());
        {
            let conn = active.conn.lock().unwrap();
            let tx = conn.unchecked_transaction().unwrap();
            assert!(journal.prepare(&tx, None, None, &active).unwrap().is_none());
            journal.write_pointer().unwrap();
            tx.commit().unwrap();
        }
        let marker = boot.join(DATA_ROOT_PENDING_FILE);
        let hold = File::options().read(true).share_mode(1).open(&marker).unwrap();
        assert!(journal.finish().is_err());
        for mode in [RestoreMode::Overwrite, RestoreMode::Merge] {
            let err = restore_at(&active, &archive, password(""), mode, &boot).unwrap_err();
            assert!(err.contains("目录切换恢复日志"), "{err}");
        }
        assert_eq!(Storage::db_instance_id(&active.conn.lock().unwrap()).unwrap(), original);
        assert_eq!(active.total_count(), 1);
        assert!(marker.is_file());
        drop(hold);
        drop(active);

        // 模拟旧版覆盖恢复已在同一路径安装了另一个实例。
        fs::rename(target.join("litepaste.db"), target.join("prior.db")).unwrap();
        let replaced = Storage::open_at(target.clone()).unwrap();
        assert_ne!(Storage::db_instance_id(&replaced.conn.lock().unwrap()).unwrap(), original);
        drop(replaced);
        reconcile_pending_relocation(&boot, None).unwrap();
        assert!(!marker.exists());
        assert!(same_local_path(&crate::storage::configured_root(&boot).unwrap().unwrap(), &target));
    }

    #[test]
    fn mode_b_rejects_extra_unique_constraints_and_incomplete_clips_without_mutation() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        source.upsert_text("one", "Editor").unwrap();
        source.upsert_text("two", "Editor").unwrap();
        for (i, clause) in ["UNIQUE ON CONFLICT IGNORE", "UNIQUE ON CONFLICT REPLACE", "", "short"]
            .iter().enumerate()
        {
            let target = sandbox.0.join(format!("target-{i}"));
            fs::create_dir(&target).unwrap();
            let db = target.join("litepaste.db");
            let raw = Connection::open(&db).unwrap();
            let extra = if *clause == "short" {
                String::new()
            } else {
                format!(",ocr_text TEXT,image_path TEXT,thumb_path TEXT,width INTEGER,height INTEGER,
                    char_count INTEGER,source_app TEXT NOT NULL DEFAULT '' {clause},pinned INTEGER")
            };
            raw.execute_batch(&format!(
                "CREATE TABLE clips(id INTEGER PRIMARY KEY,kind TEXT,content TEXT,preview TEXT,
                    hash TEXT UNIQUE,created_at INTEGER,updated_at INTEGER{extra});"
            )).unwrap();
            if clause.is_empty() {
                raw.execute_batch("CREATE UNIQUE INDEX extra ON clips(source_app)").unwrap();
            }
            drop(raw);
            let before = sha256_file(&db).unwrap();
            assert!(relocate_at(&source, &target, &sandbox.0.join("boot")).is_err());
            assert_eq!(sha256_file(&db).unwrap(), before);
            assert!(Connection::open(&db).unwrap().prepare("SELECT * FROM settings").is_err());
            assert_eq!(source.total_count(), 2);
        }
    }

    #[test]
    fn mode_b_rolls_back_when_an_incoming_group_cannot_be_preserved() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        let target = sandbox.0.join("destination");
        let dest = Storage::open_at(target.clone()).unwrap();
        for (store, name) in [(&source, "incoming"), (&dest, "existing")] {
            let id = store.upsert_text("same content", "Editor").unwrap();
            let conn = store.conn.lock().unwrap();
            conn.execute("INSERT INTO groups(name,created_at) VALUES(?1,1)", [name]).unwrap();
            let group = conn.last_insert_rowid();
            conn.execute("UPDATE clips SET group_id=?1 WHERE id=?2", params![group, id]).unwrap();
        }
        let before = full_db_content_digest(&dest.conn.lock().unwrap()).unwrap();
        drop(dest);
        let err = relocate_at(&source, &target, &sandbox.0.join("boot")).unwrap_err();
        assert!(err.contains("合并完整性复核未通过"), "{err}");
        let ro = Connection::open(target.join("litepaste.db")).unwrap();
        assert_eq!(full_db_content_digest(&ro).unwrap(), before);
        assert_eq!(source.total_count(), 1);
    }

    #[test]
    fn write_ahead_orphan_guard_aborts_when_queue_unwritable_and_ignores_plain_text_mentions() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let root = sandbox.0.join("source");
        let store = Storage::open_at(root.clone()).unwrap();
        let marker = root.join(ORPHAN_ASSETS_PENDING);
        fs::create_dir(&marker).unwrap();
        assert!(store.upsert_image(&[3, 4, 5, 255], None, 1, 1, "Cam").is_err());
        assert_eq!(store.total_count(), 0);
        assert!(fs::read_dir(root.join("images")).unwrap().next().is_none());
        fs::remove_dir(&marker).unwrap();
        let instance = Storage::db_instance_id(&store.conn.lock().unwrap()).unwrap();
        let full: Vec<_> = (0..MAX_ORPHANS).map(|i| OrphanAsset {
            name: format!("{i:064x}.png"), len: 1, hash: [0; 32], db_instance_id: instance.clone(),
        }).collect();
        write_orphan_assets(&root, &full).unwrap();
        let err = store.upsert_image(&[3, 4, 5, 255], None, 1, 1, "Cam").unwrap_err();
        assert!(err.contains("队列已满"), "{err}");
        assert!(fs::read_dir(root.join("images")).unwrap().next().is_none());
        write_orphan_assets(&root, &[]).unwrap();

        let name = format!("{}.png", "a".repeat(64));
        let path = root.join("images").join(&name);
        fs::write(&path, b"orphan").unwrap();
        let (len, hash) = sha256_file(&path).unwrap();
        record_pending_orphan_assets(&root, &instance, &[&name], len, &hash).unwrap();
        store.upsert_text(&name, "Editor").unwrap();
        store.upsert_text(&path.to_string_lossy(), "Editor").unwrap();
        let id = store.upsert_text("other", "Editor").unwrap();
        let other = sandbox.0.join("other/images").join(&name);
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE clips SET kind='image',image_path=?1,content=?1 WHERE id=?2",
            params![other.to_string_lossy(), id],
        ).unwrap();
        sweep_pending_orphan_assets(&conn, &root, true).unwrap();
        assert!(!path.exists() && !marker.exists());
    }

    #[test]
    fn mode_b_crash_after_pointer_before_tx_commit_restores_previous_pointer() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let cfg = sandbox.0.join("config");
        let a = sandbox.0.join("a");
        let b = sandbox.0.join("b");
        let source = Storage::open_at(a.clone()).unwrap();
        source.upsert_text("original", "Editor").unwrap();
        write_or_clear_data_root_pointer(&boot, &a).unwrap();
        let before = fs::read(boot.join("data_root.txt")).unwrap();
        let before_volume = fs::read(boot.join(DATA_ROOT_VOLUME_FILE)).unwrap();
        let dest = Storage::open_at(b.clone()).unwrap();
        {
            let conn = dest.conn.lock().unwrap();
            let tx = conn.unchecked_transaction().unwrap();
            let mut journal = RelocationJournal::new(&boot, &b, Some(&cfg), true).unwrap();
            journal.pre_target_db_instance_id = Some(Storage::db_instance_id(&tx).unwrap());
            let policy = extract_machine_policy_from_conn(&source.conn.lock().unwrap()).unwrap();
            let guard = journal.prepare(&tx, Some(&policy), None, &source).unwrap().unwrap();
            journal.write_pointer().unwrap();
            assert!(same_local_path(&crate::storage::configured_root(&boot).unwrap().unwrap(), &b));
            // 模拟进程退出，只有 SQLite 回滚，保留两个预写日志。
            std::mem::forget(guard);
            std::mem::forget(journal);
            tx.rollback().unwrap();
        }
        drop(dest);
        drop(source);
        assert!(relocation_pending(&boot));
        reconcile_pending_relocation(&boot, Some(&cfg)).unwrap();
        assert_eq!(fs::read(boot.join("data_root.txt")).unwrap(), before);
        assert_eq!(fs::read(boot.join(DATA_ROOT_VOLUME_FILE)).unwrap(), before_volume);
        assert!(!relocation_pending(&boot) && !cfg.join("machine_policy.staged.dpapi").exists());
        let active = Storage::open_bootstrap(&boot).unwrap();
        assert!(same_local_path(&active.data_dir(), &a));
        assert_eq!(active.total_count(), 1);
    }

    #[test]
    fn mode_a_offline_first_upgrade_crash_before_db_placement_clears_staged_policy() {
        for installed in [false, true] {
            let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
            let boot = sandbox.0.join("boot");
            let cfg = sandbox.0.join("config");
            let target = sandbox.0.join("destination");
            fs::create_dir(&target).unwrap();
            let mut fallback = Storage::open_at(sandbox.0.join("fallback")).unwrap();
            fallback.paths.config_dir = Some(cfg.clone());
            fallback.set_degraded_for_test(true);
            let stage = sandbox.0.join("migrated.db");
            let db = Storage::open_connection(&stage).unwrap();
            let mut policy = extract_machine_policy_from_conn(&db).unwrap();
            policy.insert("secret_policy".into(), "skip".into());
            let mut journal = RelocationJournal::new(&boot, &target, Some(&cfg), false).unwrap();
            let guard = journal.prepare(&db, Some(&policy), None, &fallback).unwrap().unwrap();
            checkpoint_for_relocation(&db).unwrap();
            drop(db);
            let staged = cfg.join("machine_policy.staged.dpapi");
            assert!(staged.is_file() && relocation_pending(&boot));
            assert!(crate::secrets::discard_uncommitted_staged_policy_if_tx_matches(&cfg, "other").is_err());
            assert!(staged.exists());
            std::mem::forget(guard);
            std::mem::forget(journal);
            if installed {
                move_file_no_overwrite(&stage, &target.join("litepaste.db")).unwrap();
            }
            reconcile_pending_relocation(&boot, Some(&cfg)).unwrap();
            assert!(!relocation_pending(&boot));
            if installed {
                let mut active = Storage::open_bootstrap(&boot).unwrap();
                active.paths.config_dir = Some(cfg.clone());
                assert!(same_local_path(&active.data_dir(), &target));
                assert_eq!(active.load_settings().secret_policy, "skip");
                assert!(!active.is_policy_untrusted());
            } else {
                assert!(!staged.exists() && !target.join("litepaste.db").exists());
                let _ = fallback.load_settings();
                assert!(!fallback.is_policy_untrusted());
                relocate_to_target(&fallback, &target, &boot, Some(&cfg), false).unwrap();
                assert!(!fallback.is_degraded_fallback() && !fallback.is_policy_untrusted());
            }
            assert!(!staged.exists());
        }
    }

    #[test]
    fn legacy_relocation_rollback_restores_path_without_volume_receipt() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let target = sandbox.0.join("target");
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        fs::create_dir(&target).unwrap();
        fs::create_dir(&boot).unwrap();
        let path = boot.join(DATA_ROOT_POINTER_FILE);
        let old = source.data_dir().to_string_lossy().into_owned();
        fs::write(&path, &old).unwrap();
        let db = Storage::open_connection(&sandbox.0.join("staged.db")).unwrap();
        let mut journal = RelocationJournal::new(&boot, &target, None, false).unwrap();
        assert!(journal.prepare(&db, None, None, &source).unwrap().is_none());
        let fields = journal.document.as_object_mut().unwrap();
        fields.remove("target_volume_serial");
        fields.remove("prev_volume_hex");
        journal.persist().unwrap();
        std::mem::forget(journal);
        write_or_clear_data_root_pointer(&boot, &target).unwrap();
        assert!(boot.join(DATA_ROOT_VOLUME_FILE).is_file());
        reconcile_pending_relocation(&boot, None).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), old);
        assert!(!boot.join(DATA_ROOT_VOLUME_FILE).exists());
        assert!(!relocation_pending(&boot));
    }

    #[test]
    fn pending_relocation_waits_for_offline_parent_before_rollback() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let boot = sandbox.0.join("boot");
        let cfg = sandbox.0.join("config");
        let target = sandbox.0.join("offline/data");
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        write_or_clear_data_root_pointer(&boot, &source.data_dir()).unwrap();
        let db = Storage::open_connection(&sandbox.0.join("staged.db")).unwrap();
        let policy = extract_machine_policy_from_conn(&db).unwrap();
        let mut journal = RelocationJournal::new(&boot, &target, Some(&cfg), false).unwrap();
        let guard = journal.prepare(&db, Some(&policy), None, &source).unwrap().unwrap();
        std::mem::forget(guard);
        std::mem::forget(journal);
        let staged = cfg.join("machine_policy.staged.dpapi");
        let sealed = fs::read(&staged).unwrap();
        reconcile_pending_relocation(&boot, Some(&cfg)).unwrap();
        assert!(relocation_pending(&boot) && !target.exists());
        assert!(relocation_blocks_startup(&boot));
        assert_eq!(fs::read(&staged).unwrap(), sealed);
        fs::create_dir(target.parent().unwrap()).unwrap();
        sweep_deferred_relocation_if_any(&boot, Some(&cfg));
        assert!(relocation_pending(&boot) && staged.is_file());
        reconcile_pending_relocation(&boot, Some(&cfg)).unwrap();
        assert!(!relocation_pending(&boot) && !staged.exists() && !target.exists());
        assert!(same_local_path(&crate::storage::configured_root(&boot).unwrap().unwrap(), &source.data_dir()));
    }

    #[test]
    fn mode_b_leaves_foreign_sqlite_untouched() {
        for journal in ["DELETE", "WAL"] {
            check_foreign_sqlite(journal);
        }
    }

    fn check_foreign_sqlite(journal: &str) {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        let target = sandbox.0.join("foreign");
        fs::create_dir(&target).unwrap();
        let db = target.join("litepaste.db");
        let foreign = Connection::open(&db).unwrap();
        foreign.execute_batch(&format!("PRAGMA journal_mode={journal};")).unwrap();
        foreign.execute_batch(
            "CREATE TABLE notes(id INT, body TEXT); INSERT INTO notes VALUES(1, 'foreign');",
        ).unwrap();
        drop(foreign);
        assert!(!has_db_sidecars(&db));
        let before = sha256_file(&db).unwrap();
        assert!(relocate_at(&source, &target, &sandbox.0.join("boot")).is_err());
        assert_eq!(sha256_file(&db).unwrap(), before);
        assert!(!has_db_sidecars(&db));
        let foreign = Connection::open(&db).unwrap();
        assert_eq!(foreign.query_row("SELECT body FROM notes", [], |r| r.get::<_, String>(0)).unwrap(), "foreign");
        assert!(foreign.prepare("SELECT * FROM settings").is_err());
    }

    #[test]
    fn mode_b_pointer_failure_rolls_back_in_place() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        source.upsert_text("incoming", "Editor").unwrap();
        let target = sandbox.0.join("destination");
        let db = target.join("litepaste.db");
        let dest = Storage::open_at(target.clone()).unwrap();
        dest.upsert_text("original", "Editor").unwrap();
        let mut settings = dest.load_settings();
        settings.secret_policy = "skip".into();
        settings.excluded_apps = "keepass.exe".into();
        dest.save_settings(&settings).unwrap();
        let id = Storage::db_instance_id(&dest.conn.lock().unwrap()).unwrap();
        let digest = full_db_content_digest(&dest.conn.lock().unwrap()).unwrap();
        drop(dest);
        let boot = sandbox.0.join("boot");
        let cfg = sandbox.0.join("config");
        BEFORE_TARGET_POINTER.with(|hook| hook.set(Some(|dir| {
            let db = dir.join("litepaste.db");
            assert!(db.is_file());
            let other = Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
            other.busy_timeout(std::time::Duration::ZERO).unwrap();
            assert!(other.execute("INSERT INTO settings VALUES('late','commit')", []).is_err());
            // 在读取原指针之后制造写入失败。
            fs::create_dir_all(dir.parent().unwrap().join("boot/data_root.txt")).unwrap();
        })));
        assert!(relocate_to_target(&source, &target, &boot, Some(&cfg), false).is_err());
        assert!(boot.join("data_root.txt").is_dir());
        assert!(!cfg.join("machine_policy.staged.dpapi").exists());
        assert!(db.is_file());
        let original = Connection::open(&db).unwrap();
        assert_eq!(Storage::db_instance_id(&original).unwrap(), id);
        assert_eq!(full_db_content_digest(&original).unwrap(), digest);
        assert_eq!(source.total_count(), 1);
    }

    #[test]
    fn mode_a_external_commit_preserves_copied_images_and_icons_too() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        let (id, image, _) = source.upsert_image(&[3, 4, 5, 255], None, 1, 1, "Cam").unwrap();
        let thumb = PathBuf::from(source.get_by_id(id).unwrap().unwrap().thumb_path);
        let icon = source.data_dir().join("app_icons/app_0123456789abcdef01234567.png");
        fs::write(&icon, b"icon").unwrap();
        source.conn.lock().unwrap().execute(
            "UPDATE clips SET source_exe=?1 WHERE id=?2", params![icon.to_string_lossy(), id],
        ).unwrap();
        let target = sandbox.0.join("destination");
        let boot = sandbox.0.join("boot");
        let cfg = sandbox.0.join("config");
        AFTER_MODE_A_PLACEMENT.with(|hook| hook.set(Some(|db| {
            Connection::open(db).unwrap().execute("INSERT INTO settings VALUES('late','commit')", []).unwrap();
        })));
        let err = relocate_to_target(&source, &target, &boot, Some(&cfg), false).unwrap_err();
        assert!(err.contains("外部修改"), "{err}");
        assert!(!cfg.join("machine_policy.staged.dpapi").exists());
        assert!(!relocation_pending(&boot));
        for original in [image, thumb, icon] {
            let copied = target.join(original.strip_prefix(source.data_dir()).unwrap());
            assert_eq!(sha256_file(&copied).unwrap(), sha256_file(&original).unwrap());
        }
        let placed = Connection::open_with_flags(target.join("litepaste.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(placed.query_row("SELECT value FROM settings WHERE key='late'", [], |r| r.get::<_, String>(0)).unwrap(), "commit");
    }

    #[test]
    fn busy_orphan_blocks_migration_and_is_swept_after_unlock() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::Arc;
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let root = sandbox.0.join("source");
        let source = Storage::open_at(root.clone()).unwrap();
        let held = Arc::new(Mutex::new(None));
        let handle = held.clone();
        {
            let conn = source.conn.lock().unwrap();
            conn.create_scalar_function("hold_original", 1, rusqlite::functions::FunctionFlags::SQLITE_UTF8, move |ctx| {
                let path: String = ctx.get(0)?;
                *handle.lock().unwrap() = Some(File::options().read(true).share_mode(1).open(path).unwrap());
                Ok(1)
            }).unwrap();
            conn.execute_batch("CREATE TEMP TRIGGER reject_image BEFORE INSERT ON clips BEGIN
                SELECT hold_original(new.image_path); SELECT RAISE(ABORT, 'reject'); END;").unwrap();
        }
        assert!(source.upsert_image(&[3, 7, 8, 255], None, 1, 1, "Camera").is_err());
        assert_eq!(source.total_count(), 0);
        let marker = root.join(ORPHAN_ASSETS_PENDING);
        let items = read_orphan_assets(&root).unwrap();
        assert_eq!(items.len(), 1);
        let image = root.join("images").join(&items[0].name);
        assert!(image.is_file() && marker.is_file());
        let err = relocate_at(&source, &sandbox.0.join("target"), &sandbox.0.join("boot")).unwrap_err();
        assert!(err.contains("待擦除未入库"), "{err}");
        drop(held.lock().unwrap().take());
        drop(source);
        let reopened = Storage::open_at(root.clone()).unwrap();
        reopened.purge_expired_deleted(300_000, 200).unwrap();
        assert!(!image.exists() && !marker.exists());
    }

    #[test]
    fn orphan_queue_protects_referenced_and_replaced_files() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let root = sandbox.0.join("source");
        let store = Storage::open_at(root.clone()).unwrap();
        let (id, image, _) = store.upsert_image(&[3, 4, 5, 255], None, 1, 1, "Camera").unwrap();
        let name = image.file_name().unwrap().to_str().unwrap();
        let (len, hash) = sha256_file(&image).unwrap();
        let instance = Storage::db_instance_id(&store.conn.lock().unwrap()).unwrap();
        record_pending_orphan_assets(&root, &instance, &[name], len, &hash).unwrap();
        record_pending_orphan_assets(&root, &instance, &[name], len, &hash).unwrap();
        assert_eq!(read_orphan_assets(&root).unwrap().len(), 1);
        let conn = store.conn.lock().unwrap();
        conn.execute("UPDATE clips SET deleted_at=123, image_path='',content=upper(content) WHERE id=?1", [id]).unwrap();
        sweep_pending_orphan_assets(&conn, &root, true).unwrap();
        assert!(image.is_file());
        conn.execute("DELETE FROM clips WHERE id=?1", [id]).unwrap();
        record_pending_orphan_assets(&root, &instance, &[name], len, &hash).unwrap();
        fs::write(&image, b"changed").unwrap();
        sweep_pending_orphan_assets(&conn, &root, true).unwrap();
        assert_eq!(fs::read(&image).unwrap(), b"changed");
        assert!(!root.join(ORPHAN_ASSETS_PENDING).exists());
    }

    #[test]
    fn corrupt_or_rebuilt_replacement_preserves_overwrite_backup() {
        use std::os::windows::fs::OpenOptionsExt;
        thread_local! {
            static HOLD: std::cell::Cell<Option<File>> = const { std::cell::Cell::new(None) };
        }

        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        source.upsert_text("installed", "Editor").unwrap();
        let archive = sandbox.0.join("restore.zip");
        export(&source, &archive, password("")).unwrap();
        let target = sandbox.0.join("destination");
        let previous = crate::storage::previous_dir(&target);
        let marker = target.join(CLEANUP_PENDING);
        let boot = sandbox.0.join("boot");
        let dest = Storage::open_at(target.clone()).unwrap();
        dest.upsert_image(&[8, 7, 6, 255], None, 1, 1, "Cam").unwrap();
        AFTER_OVERWRITE_SWAP.with(|hook| hook.set(Some(|dir| {
            let image = fs::read_dir(dir.join("images")).unwrap().next().unwrap().unwrap().path();
            HOLD.with(|hold| hold.set(Some(File::options().read(true).share_mode(1).open(image).unwrap())));
        })));
        restore(&dest, &archive, password(""), RestoreMode::Overwrite).unwrap();
        let sealed = fs::read(&marker).unwrap();
        let receipt = parse_cleanup_receipt(&sealed, &target, &previous, false).unwrap();
        assert_eq!(receipt.installed_db_instance_id, Storage::db_instance_id(&dest.conn.lock().unwrap()).unwrap());
        let prev_db = previous.join("litepaste.db");
        let before = sha256_file(&prev_db).unwrap();
        drop(dest);
        fs::write(target.join("litepaste.db"), b"corrupt").unwrap();
        HOLD.with(|hold| drop(hold.take()));
        retry_cleanup(&target, false);
        assert!(relocate_at(&source, &target, &boot).is_err());
        assert_eq!(fs::read(&marker).unwrap(), sealed);
        assert_eq!(sha256_file(&prev_db).unwrap(), before);

        let rebuilt = Storage::open_at(target.clone()).unwrap();
        assert!(rebuilt.startup_warning().is_some());
        {
            let conn = rebuilt.conn.lock().unwrap();
            assert_ne!(Storage::db_instance_id(&conn).unwrap(), receipt.installed_db_instance_id);
            retry_cleanup_with_conn(&target, Some(&conn), false);
        }
        drop(rebuilt);
        let err = relocate_at(&source, &target, &boot).unwrap_err();
        assert!(err.contains("实例与清理凭证不匹配"), "{err}");
        assert_eq!(fs::read(marker).unwrap(), sealed);
        assert_eq!(sha256_file(&prev_db).unwrap(), before);
    }

    #[test]
    fn legacy_reconnect_rolls_back_new_instance_on_pointer_failure() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let cfg = sandbox.0.join("config");
        let boot = sandbox.0.join("boot");
        let target = sandbox.0.join("legacy");
        fs::create_dir(&target).unwrap();
        let db = target.join("litepaste.db");
        {
            // 直接构造旧版库，不能通过新版 open_connection 提前生成实例标识。
            let raw = Connection::open(&db).unwrap();
            raw.execute_batch(
                "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO settings VALUES('secret_policy','skip'),('excluded_apps','keepass.exe');
                 CREATE TABLE clips(id INTEGER PRIMARY KEY AUTOINCREMENT,kind TEXT NOT NULL,
                    content TEXT NOT NULL,preview TEXT NOT NULL,ocr_text TEXT NOT NULL DEFAULT '',
                    hash TEXT NOT NULL UNIQUE,image_path TEXT NOT NULL DEFAULT '',thumb_path TEXT NOT NULL DEFAULT '',
                    width INTEGER NOT NULL DEFAULT 0,height INTEGER NOT NULL DEFAULT 0,
                    char_count INTEGER NOT NULL DEFAULT 0,source_app TEXT NOT NULL DEFAULT '',
                    pinned INTEGER NOT NULL DEFAULT 0,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL);",
            ).unwrap();
            crate::storage::initialize_search(&raw).unwrap();
            crate::storage::migrate_v03_schema(&raw).unwrap();
            crate::storage::migrate_v04_schema(&raw).unwrap();
            crate::storage::migrate_v06_schema(&raw).unwrap();
            assert!(Storage::db_instance_id(&raw).is_err());
        }
        let mut fallback = Storage::open_at(sandbox.0.join("fallback")).unwrap();
        fallback.paths.config_dir = Some(cfg.clone());
        fallback.set_degraded_for_test(true);
        AFTER_MODE_B_COPY.with(|hook| hook.set(Some(|dir| {
            let parent = dir.parent().unwrap();
            assert!(!parent.join("config/machine_policy.staged.dpapi").exists());
            fs::create_dir_all(parent.join("boot/data_root.txt")).unwrap();
        })));
        assert!(relocate_to_target(&fallback, &target, &boot, Some(&cfg), false).is_err());
        fs::remove_dir(boot.join("data_root.txt")).unwrap();
        assert!(!cfg.join("machine_policy.staged.dpapi").exists());
        assert!(!cfg.join("machine_policy.dpapi").exists());
        assert!(!relocation_pending(&boot));
        assert!(Storage::db_instance_id(&Connection::open(&db).unwrap()).is_err());
        let mut reopened = Storage::open_at(target.clone()).unwrap();
        reopened.paths.config_dir = Some(cfg.clone());
        let id = Storage::db_instance_id(&reopened.conn.lock().unwrap()).unwrap();
        assert_eq!(id.len(), 32);
        assert_eq!(reopened.load_settings().secret_policy, "skip");
        assert!(!reopened.is_policy_untrusted());
        drop(reopened);
        relocate_to_target(&fallback, &target, &boot, Some(&cfg), false).unwrap();
        assert_eq!(Storage::db_instance_id(&fallback.conn.lock().unwrap()).unwrap(), id);
        assert_eq!(fallback.load_settings().excluded_apps, "keepass.exe");
        assert!(!fallback.is_policy_untrusted());
        assert!(cfg.join("machine_policy.dpapi").is_file());
        assert!(!cfg.join("machine_policy.staged.dpapi").exists());
        let live = fallback.conn.lock().unwrap();
        for (pragma, expected) in [("PRAGMA journal_mode", "wal"), ("PRAGMA locking_mode", "normal")] {
            assert_eq!(live.query_row(pragma, [], |r| r.get::<_, String>(0)).unwrap(), expected);
        }
        assert!(crate::storage::search_complete(&live).unwrap());
        assert!(!live.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_database_list WHERE name='incoming')", [], |r| r.get::<_, bool>(0),
        ).unwrap());
        assert!(!fs::read_dir(&target).unwrap().flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".litepaste-stage-")));
    }

    #[test]
    fn mode_b_rollback_preserves_replaced_image() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        let target = sandbox.0.join("destination");
        let (id, image, _) = source.upsert_image(&[2, 3, 4, 255], None, 1, 1, "Cam").unwrap();
        let hash = source.get_by_id(id).unwrap().unwrap().hash;
        {
            let dest = Storage::open_at(target.clone()).unwrap();
            let (other, _, _) = dest.upsert_image(&[5, 6, 7, 255, 8, 9, 10, 255], None, 2, 1, "Cam").unwrap();
            dest.conn.lock().unwrap().execute(
                "UPDATE clips SET hash=?1 WHERE id=?2", params![hash, other],
            ).unwrap();
        }
        // 在复制和冲突检测之间模拟同步软件替换文件，长度不变。
        AFTER_MODE_B_COPY.with(|hook| hook.set(Some(|dir| {
            let hash = crate::clipboard::compute_static_rgba_hash(1, 1, &[2, 3, 4, 255]);
            let path = dir.join("images").join(format!("{hash}.png"));
            let mut bytes = fs::read(&path).unwrap();
            bytes[0] ^= 1;
            fs::remove_file(&path).unwrap();
            fs::write(path, bytes).unwrap();
        })));
        let err = relocate_at(&source, &target, &sandbox.0.join("boot")).unwrap_err();
        assert!(err.contains("同哈希但内容不一致"), "{err}");
        let mut changed = fs::read(&image).unwrap();
        changed[0] ^= 1;
        assert_eq!(fs::read(target.join("images").join(image.file_name().unwrap())).unwrap(), changed);
        assert!(!target.join("images").join(format!("{hash}_thumb.png")).exists());
    }

    #[test]
    fn rollback_preserves_changed_databases_and_original_backup() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let root = &sandbox.0;
        let db = root.join("litepaste.db");
        for existing in [false, true] {
            let mut rollback = RelocateRollbackGuard::new(root, true);
            fs::write(&db, b"placed").unwrap();
            let (len, hash) = sha256_file(&db).unwrap();
            let backup = root.join("backup.db");
            if existing {
                fs::write(&backup, b"original").unwrap();
                rollback.prev_target_backup = Some((backup.clone(), db.clone(), len, hash));
            } else {
                rollback.created_db = Some((db.clone(), len, hash));
            }
            fs::write(&db, b"edited").unwrap();
            assert!(rollback.rollback_now("failed".into()).contains("变更"));
            assert_eq!(fs::read(&db).unwrap(), b"edited");
            if existing {
                assert_eq!(fs::read(backup).unwrap(), b"original");
            }
        }
    }

    #[test]
    fn failed_pointer_write_rolls_back_post_policy_database() {
        for existing in [false, true] {
            let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
            let source = Storage::open_at(sandbox.0.join("source")).unwrap();
            source.upsert_text("incoming", "Editor").unwrap();
            let target = sandbox.0.join("destination");
            if existing {
                let other = Storage::open_at(target.clone()).unwrap();
                other.upsert_text("original", "Editor").unwrap();
            }
            let boot = sandbox.0.join("boot");
            fs::create_dir_all(boot.join("data_root.txt")).unwrap();
            let cfg = sandbox.0.join("config");
            assert!(relocate_to_target(&source, &target, &boot, Some(&cfg), false).is_err());
            assert!(!cfg.join("machine_policy.staged.dpapi").exists());
            if existing {
                let restored = Storage::open_at(target).unwrap();
                assert_eq!(restored.total_count(), 1);
                assert_eq!(restored.query("all", "text", "", 1).unwrap().0[0].content, "original");
            } else {
                assert!(!target.join("litepaste.db").exists());
            }
        }
    }

    #[test]
    fn destination_pin_excludes_writes_deletes_and_renames() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let dest = sandbox.0.join("dest.png");
        fs::write(&dest, b"image").unwrap();
        let (len, hash) = sha256_file(&dest).unwrap();
        let pin = open_verified_readonly_pin(&dest, len, &hash).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"image");
        assert!(fs::write(&dest, b"other").is_err());
        assert!(fs::rename(&dest, sandbox.0.join("moved.png")).is_err());
        assert!(fs::remove_file(&dest).is_err());
        drop(pin);
        fs::write(&dest, b"other").unwrap();
        assert!(open_verified_readonly_pin(&dest, len, &hash).is_none());
    }

    #[test]
    fn trusted_relocate_accepts_only_local_disk_prefixes() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let root = clean_local_path(&sandbox.0.canonicalize().unwrap());
        let images = root.join("images");
        fs::create_dir(&images).unwrap();
        let image = images.join(format!("{}.png", "a".repeat(64)));
        fs::write(&image, b"image").unwrap();
        let verbatim = image.canonicalize().unwrap();
        assert!(verbatim.to_string_lossy().starts_with(r"\\?\"));
        for path in [&image, &verbatim] {
            assert_eq!(
                resolve_trusted_relocate_image_path(path.to_str().unwrap(), &root, &[]).as_ref(),
                Some(&verbatim),
            );
        }
        for raw in [r"\\server\share\a.png", r"\\?\UNC\server\share\a.png",
                    r"\\.\C:\a.png", r"\\?\GLOBALROOT\Device\a.png", "//server/share/a.png"] {
            assert!(is_unc_like(Path::new(raw)));
            assert!(resolve_trusted_relocate_image_path(raw, &root, &[]).is_none());
        }
    }

    #[test]
    fn mode_b_retries_valid_target_cleanup_without_losing_receipt() {
        use std::os::windows::fs::OpenOptionsExt;

        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        let target = sandbox.0.join("destination");
        let previous = crate::storage::previous_dir(&target);
        let marker = target.join(CLEANUP_PENDING);
        let boot = sandbox.0.join("boot");
        fs::create_dir_all(previous.join("images")).unwrap();
        let locked = {
            let dest = Storage::open_at(target.clone()).unwrap();
            let (_, image, _) = dest.upsert_image(&[12, 13, 14, 255], None, 1, 1, "Cam").unwrap();
            dest.conn.lock().unwrap().execute(
                "VACUUM INTO ?1", [previous.join("litepaste.db").to_string_lossy().as_ref()],
            ).unwrap();
            let copy = previous.join("images").join(image.file_name().unwrap());
            fs::copy(image, &copy).unwrap();
            copy
        };
        issue_cleanup_marker(&target, &previous).unwrap();
        let receipt = fs::read(&marker).unwrap();
        let late = previous.join("litepaste.db-journal");
        fs::write(&late, b"late journal").unwrap();
        assert!(relocate_at(&source, &target, &boot).is_err());
        assert_eq!(fs::read(&marker).unwrap(), receipt);
        assert_eq!(fs::read(&late).unwrap(), b"late journal");
        fs::remove_file(late).unwrap();
        let hold = File::options().read(true).share_mode(1).open(&locked).unwrap();
        let err = relocate_at(&source, &target, &boot).unwrap_err();
        assert!(err.contains("尚未完成清理"), "{err}");
        assert_eq!(fs::read(&marker).unwrap(), receipt);
        assert!(locked.is_file() && previous.join("litepaste.db").is_file());
        drop(hold);
        let report = relocate_at(&source, &target, &boot).unwrap();
        assert_eq!(report.kind, RelocateKind::MergedExisting);
        assert!(!marker.exists() && !previous.exists());
    }

    #[test]
    fn mode_b_rejects_external_collision_even_with_identical_bytes() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let source = Storage::open_at(sandbox.0.join("source")).unwrap();
        let target = sandbox.0.join("target_db");
        let external = sandbox.0.join("personal.png");
        let pixels = [9, 8, 7, 255];
        let (id, path, _) = source.upsert_image(&pixels, None, 1, 1, "Cam").unwrap();
        fs::copy(path, &external).unwrap();
        source.conn.lock().unwrap().execute(
            "UPDATE clips SET image_path=?1 WHERE id=?2",
            params![external.to_string_lossy(), id],
        ).unwrap();
        {
            let dest = Storage::open_at(target.clone()).unwrap();
            dest.upsert_image(&pixels, None, 1, 1, "Cam").unwrap();
            dest.conn.lock().unwrap().execute_batch(
                "PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;",
            ).unwrap();
        }
        let db = target.join("litepaste.db");
        let before = sha256_file(&db).unwrap();
        let err = relocate_at(&source, &target, &sandbox.0.join("boot")).unwrap_err();
        assert!(err.contains("同哈希图片路径不受信任"), "{err}");
        assert_eq!(sha256_file(&db).unwrap(), before);
        assert!(external.is_file());
    }

    #[test]
    fn full_digest_detects_changes_hidden_from_clip_aggregates() {
        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let store = Storage::open_at(sandbox.0.join("digest")).unwrap();
        let id = store.upsert_text("first", "Editor").unwrap();
        store.upsert_text("second", "Editor").unwrap();
        let conn = store.conn.lock().unwrap();
        conn.execute("INSERT INTO clip_payloads(clip_id,html_blob,rtf_blob) VALUES(?1,X'',X'')", [id]).unwrap();
        conn.execute_batch(
            "INSERT INTO groups(name, created_at) VALUES('old', 1);
             INSERT INTO settings(key, value) VALUES('__policy_tx_id', 'old');",
        ).unwrap();
        let fp = db_state_fingerprint(&conn).unwrap();
        let mut digest = full_db_content_digest(&conn).unwrap();
        assert_eq!(digest, full_db_content_digest(&conn).unwrap());
        for update in [
            "UPDATE clip_payloads SET html_blob=X'0102'",
            "UPDATE groups SET name='new'",
            "UPDATE settings SET value='new' WHERE key='__policy_tx_id'",
            "UPDATE clips SET note='new' WHERE id=(SELECT MIN(id) FROM clips)",
        ] {
            assert_eq!(conn.execute(update, []).unwrap(), 1);
            assert_eq!(db_state_fingerprint(&conn).unwrap(), fp);
            let after = full_db_content_digest(&conn).unwrap();
            assert_ne!(after, digest, "{update}");
            digest = after;
        }
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;").unwrap();
        drop(conn);
        let path = store.data_dir().join("litepaste.db");
        drop(store);
        let (len, hash) = verify_retired_db(&path, &digest).unwrap();
        assert_eq!(sha256_file(&path).unwrap(), (len, hash));
        Connection::open(&path).unwrap().execute("UPDATE groups SET name='late'", []).unwrap();
        assert!(verify_retired_db(&path, &digest).is_none());
        assert!(matches!(
            remove_verified_file_atomic(&path, len, &hash),
            RemoveFileOutcome::ForeignMismatch
        ));
        assert!(path.exists());
    }

    #[test]
    fn cleanup_retries_only_confirmed_previous_directory() {
        let store = crate::storage::tests::fixture();
        let root = store.data_dir();
        // 先写入一张真实受管图片以验证整目录重命名至 `.bak_prev` 后原逻辑根路径图片仍能通过纯受管目录核验（P1-01）
        store
            .upsert_image(&[33, 66, 99, 255], None, 1, 1, "Editor")
            .unwrap();
        let archive = root.with_extension("overwrite-seq.zip");
        export(&store, &archive, password("")).unwrap();

        let previous = crate::storage::previous_dir(&root);
        fs::create_dir_all(previous.join("images")).unwrap();
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "VACUUM INTO ?1",
                [previous.join("litepaste.db").to_string_lossy().as_ref()],
            )
            .unwrap();
        for entry in fs::read_dir(root.join("images")).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), previous.join("images").join(entry.file_name())).unwrap();
        }
        // 1. 无标记时不删除
        retry_cleanup(&root, false);
        assert!(previous.exists());
        // 2. P0-05: 空白标记或伪造明文标记一律拒绝删除，并自动清除无效标记
        fs::write(root.join(CLEANUP_PENDING), []).unwrap();
        retry_cleanup(&root, false);
        assert!(previous.exists() && !root.join(CLEANUP_PENDING).exists());
        fs::write(root.join(CLEANUP_PENDING), b"forged-token").unwrap();
        retry_cleanup(&root, false);
        assert!(previous.exists() && !root.join(CLEANUP_PENDING).exists());
        // 3. 本机 DPAPI 签发且绑定 ctime + db_sha256 的合法回滚目录正常清理（含原根前缀图片 P1-01）
        issue_cleanup_marker(&root, &previous).unwrap();
        retry_cleanup(&root, false);
        assert!(!previous.exists() && !root.join(CLEANUP_PENDING).exists());
        // 4. 含图片的纯受管目录连续两次 Overwrite 覆盖恢复均不残留 `.bak_prev`
        restore(&store, &archive, password(""), RestoreMode::Overwrite).unwrap();
        assert!(!previous.exists());
        restore(&store, &archive, password(""), RestoreMode::Overwrite).unwrap();
        assert!(!previous.exists());
        let _ = fs::remove_file(archive);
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

    #[test]
    fn switching_without_migration_preserves_source_and_never_merges() {
        let sandbox = TempDir::new(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/storage-tests")).unwrap();
        let original = sandbox.0.join("original");
        let other = sandbox.0.join("other");
        let blank = sandbox.0.join("blank");
        let store = Storage::open_at(original.clone()).unwrap();
        store.upsert_text("original-only", "Editor").unwrap();
        let second = Storage::open_at(other.clone()).unwrap();
        second.upsert_text("other-only", "Editor").unwrap();
        drop(second);
        assert!(switch_data_dir(&store, &other, false).is_err());
        assert!(switch_data_dir(&store, &blank, true).is_err());
        assert_eq!(switch_data_dir(&store, &other, true).unwrap().kind, RelocateKind::Loaded);
        assert_eq!(store.total_count(), 1);
        assert_eq!(store.query("all","","other-only",10).unwrap().1, 1);
        assert_eq!(switch_data_dir(&store, &blank, false).unwrap().kind, RelocateKind::Initialized);
        assert_eq!(store.total_count(), 0);
        assert!(store.upsert_image(&[0,0,0,255],None,1,1,"Snipaste").is_ok());
        assert_eq!(Storage::open_at(original).unwrap().total_count(), 1);
        assert_eq!(Storage::open_at(other).unwrap().total_count(), 1);
    }

    #[test]
    fn three_mode_relocate_merge_reset_and_selective_old_dir_cleanup() {
        let sandbox = TempDir::new(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join("storage-tests"),
        )
        .unwrap();
        let bootstrap = sandbox.0.join("bootstrap_data");
        let store = Storage::open_at(bootstrap.clone()).unwrap();

        // 在 bootstrap 中同时放置 LitePaste 数据与用户个人非受管文件，验证迁出时仅清理受管文件且保留 data_root.txt 与个人文件
        store.upsert_text("bootstrap clip", "Editor").unwrap();
        let (boot_img_id, boot_img, _) = store
            .upsert_image(&[12, 34, 56, 255], None, 1, 1, "Snipaste")
            .unwrap();
        let boot_thumb = PathBuf::from(
            store
                .get_by_id(boot_img_id)
                .unwrap()
                .unwrap()
                .thumb_path,
        );
        let mut custom_cfg = store.load_settings();
        custom_cfg.pause_hotkey = "Ctrl+Alt+P".into();
        custom_cfg.panel_shortcuts.copy_only = "Alt+C".into();
        store.save_settings(&custom_cfg).unwrap();

        let personal_photo = bootstrap.join("images").join("family_photo.jpg");
        let personal_note = bootstrap.join("my_notes.txt");
        fs::write(&personal_photo, b"precious photo").unwrap();
        fs::write(&personal_note, b"keep this note").unwrap();

        // 禁止迁入当前目录子文件夹与 UNC 路径
        assert!(relocate_at(&store, &bootstrap.join("sub_inside"), &bootstrap).is_err());
        assert!(relocate_at(&store, Path::new(r"\\server\share\lp"), &bootstrap).is_err());

        // 1. 非空普通文件夹 -> 自动创建 LitePasteData 子目录并迁移；原 bootstrap 清理受管库/图但保留 data_root.txt 与个人文件
        let general_dir = sandbox.0.join("GeneralWorkspace");
        fs::create_dir_all(&general_dir).unwrap();
        fs::write(general_dir.join("project.md"), b"# Project").unwrap();
        let rep1 = relocate_at(&store, &general_dir, &bootstrap).unwrap();
        assert_eq!(rep1.kind, RelocateKind::CreatedSubfolder { merged: false });
        assert!(same_local_path(&rep1.path, &general_dir.join("LitePasteData")));
        assert!(bootstrap.join("data_root.txt").is_file());
        assert!(bootstrap.join(DATA_ROOT_VOLUME_FILE).is_file());
        assert!(!bootstrap.join("litepaste.db").exists());
        assert!(!boot_img.exists() && !boot_thumb.exists());
        assert!(personal_photo.is_file() && personal_note.is_file());
        assert!(general_dir.join("project.md").is_file());

        // 2. 目标目录已有另一份有效 litepaste.db -> 无损合并双方记录与分组，且保留当前活动设置/快捷键，清理上一个 LitePasteData
        let pre_existing_dir = sandbox.0.join("ExistingVault");
        {
            let other = Storage::open_at(pre_existing_dir.clone()).unwrap();
            let grp = other.create_group("历史老分组").unwrap();
            let oid = other
                .upsert_text_full(
                    "vault rich clip",
                    "Browser",
                    "",
                    Some(b"<b>vault</b>"),
                    None,
                    false,
                )
                .unwrap();
            other.set_item_group(oid, grp).unwrap();
            other
                .upsert_image(&[99, 88, 77, 255], None, 1, 1, "Paint")
                .unwrap();
            let mut foreign_cfg = other.load_settings();
            foreign_cfg.run_as_admin = true;
            foreign_cfg.pause_hotkey = "Alt+F12".into();
            other.save_settings(&foreign_cfg).unwrap();
        }
        let rep2 = relocate_at(&store, &pre_existing_dir, &bootstrap).unwrap();
        assert_eq!(rep2.kind, RelocateKind::MergedExisting);
        assert!(!general_dir.join("LitePasteData").exists());
        assert!(general_dir.join("project.md").is_file());
        assert_eq!(store.total_count(), 4);
        assert_eq!(store.query("all", "image", "", 20).unwrap().1, 2);
        assert!(store
            .query("all", "image", "", 20)
            .unwrap()
            .0
            .iter()
            .all(|r| Path::new(&r.image_path).is_file()
                && Path::new(&r.image_path).starts_with(pre_existing_dir.join("images"))));
        let active_cfg = store.load_settings();
        assert!(!active_cfg.run_as_admin);
        assert_eq!(active_cfg.pause_hotkey, "Ctrl+Alt+P");
        assert_eq!(active_cfg.panel_shortcuts.copy_only, "Alt+C");

        // 3. 恶意触发器注入的目标数据库必须被拦截，且不破坏当前库
        let poisoned_dir = sandbox.0.join("PoisonedVault");
        {
            let bad = Storage::open_at(poisoned_dir.clone()).unwrap();
            bad.conn
                .lock()
                .unwrap()
                .execute_batch(
                    "CREATE TRIGGER pwn AFTER INSERT ON settings BEGIN UPDATE settings SET value='1' WHERE key='run_as_admin'; END;",
                )
                .unwrap();
        }
        assert!(relocate_at(&store, &poisoned_dir, &bootstrap).is_err());
        assert!(same_local_path(&store.data_dir(), &pre_existing_dir));
        assert!(!store.load_settings().run_as_admin);

        // 4. 一键恢复默认目录 (bootstrap) -> 即使 bootstrap 内仍有 data_root.txt 与个人文件也能直接迁回并移除 data_root.txt，且清理 ExistingVault
        let rep3 = relocate_to_target(&store, &bootstrap, &bootstrap, None, true).unwrap();
        assert_eq!(rep3.kind, RelocateKind::ResetToDefault { merged: false });
        assert!(same_local_path(&store.data_dir(), &bootstrap));
        assert!(!bootstrap.join("data_root.txt").exists());
        assert!(!bootstrap.join(DATA_ROOT_VOLUME_FILE).exists());
        assert!(!pre_existing_dir.exists());
        assert!(personal_photo.is_file() && personal_note.is_file());
        assert_eq!(store.total_count(), 4);
    }

    #[test]
    fn relocate_guards_collisions_tombstones_recovery_backups_external_files_and_degraded_id() {
        let sandbox = TempDir::new(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join("storage-tests"),
        )
        .unwrap();
        let cfg_dir = sandbox.0.join("app_config");
        let boot = sandbox.0.join("boot_src");
        let mut store = Storage::open_at(boot.clone()).unwrap();
        store.paths.config_dir = Some(cfg_dir.clone());
        let (untrusted, warn) =
            reconcile_startup_machine_policy(&store.conn.lock().unwrap(), &cfg_dir, false);
        assert!(!untrusted && warn.is_none());

        let (img_id, src_img_path, _) = store
            .upsert_image(&[10, 20, 30, 255], None, 1, 1, "Editor")
            .unwrap();
        // 大小写不一致的 Images 路径仍必须被完整重映射
        let mixed_case_img = boot
            .join("Images")
            .join(src_img_path.file_name().unwrap())
            .to_string_lossy()
            .into_owned();
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE clips SET image_path = ?1, content = ?1 WHERE id = ?2",
                params![mixed_case_img, img_id],
            )
            .unwrap();

        // 1. P0-02: 目标目录存在同名但内容损坏/不一致的零字节图片 -> 必须拒绝迁移并回滚，绝不删除原图
        let colliding_vault = sandbox.0.join("CollidingVault");
        let _ = Storage::open_at(colliding_vault.clone()).unwrap();
        fs::write(
            colliding_vault
                .join("images")
                .join(src_img_path.file_name().unwrap()),
            b"",
        )
        .unwrap();
        assert!(relocate_to_target(&store, &colliding_vault, &boot, Some(&cfg_dir), false).is_err());
        assert!(src_img_path.is_file());

        // 2. P0-05: 旧目录中的恢复隔离库与 pre_v06 快照在迁出时绝不可被自动删除
        let corrupt_keep = boot.join("litepaste.db.corrupt-1700000000");
        let prev06_keep = boot.join("litepaste.pre_v06.db.bak");
        fs::write(&corrupt_keep, b"quarantined").unwrap();
        fs::write(&prev06_keep, b"prev06").unwrap();

        // 3. P0-03: 敏感截图墓碑若正被外部句柄占用，必须阻断迁移，绝不将敏感图片复制到新目录
        let (sens_id, sens_img, _) = store
            .upsert_image(&[77, 88, 99, 255], None, 1, 1, "SecretSnap")
            .unwrap();
        store
            .conn
            .lock()
            .unwrap()
            .execute("UPDATE clips SET deleted_at = 1 WHERE id = ?1", [sens_id])
            .unwrap();
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _lock_handle = fs::OpenOptions::new()
                .read(true)
                .share_mode(1) // 仅允许共享读，禁止删除
                .open(&sens_img)
                .unwrap();
            let blocked_dest = sandbox.0.join("BlockedDest");
            assert!(relocate_to_target(&store, &blocked_dest, &boot, Some(&cfg_dir), false).is_err());
            assert!(!blocked_dest.exists());
        }
        // 释放占用后再次迁移：敏感墓碑被原地擦除且绝不会出现在新目录，同时恢复备份文件保留在原目录
        let clean_dest = sandbox.0.join("CleanDest");
        relocate_to_target(&store, &clean_dest, &boot, Some(&cfg_dir), false).unwrap();
        assert!(!sens_img.exists());
        assert!(
            !clean_dest
                .join("images")
                .join(sens_img.file_name().unwrap())
                .exists()
        );
        assert!(corrupt_keep.is_file() && prev06_keep.is_file());
        let remapped_item = store.get_by_id(img_id).unwrap().unwrap();
        assert!(Path::new(&remapped_item.image_path).is_file());
        assert!(crate::clipboard::path_under_dir(
            Path::new(&remapped_item.image_path),
            &clean_dest.join("images")
        ));

        // 4. P0-01/03/04/07/08/09: 外部目标库含恶意墓碑 (images\family.jpg)、相对穿越图片路径 (images\..\..\outside_secret.png)、未签名设置与同文异备注
        let external_host_img = sandbox.0.join("outside_secret.png");
        image::RgbaImage::from_pixel(1, 1, image::Rgba([5, 6, 7, 255]))
            .save(&external_host_img)
            .unwrap();
        let spoofed_dir = sandbox.0.join("SpoofedUsb");
        let family_photo = spoofed_dir.join("images").join("family.jpg");
        {
            let spoof = Storage::open_at(spoofed_dir.clone()).unwrap();
            fs::write(&family_photo, b"precious_photo").unwrap();
            // 插入一条外部墓碑企图诱骗合并清理删掉 family.jpg，以及一条含 .. 穿越的伪造 image 记录
            let (tomb_id, _, _) = spoof
                .upsert_image(&[1, 2, 3, 255], None, 1, 1, "Cam")
                .unwrap();
            let (trav_id, _, _) = spoof
                .upsert_image(&[9, 8, 7, 255], None, 1, 1, "Cam")
                .unwrap();
            let traversal_path = format!(
                "{}\\..\\..\\outside_secret.png",
                spoofed_dir.join("images").display()
            );
            spoof
                .conn
                .lock()
                .unwrap()
                .execute(
                    "UPDATE clips SET deleted_at = 1, image_path = ?1 WHERE id = ?2",
                    params![family_photo.to_string_lossy().into_owned(), tomb_id],
                )
                .unwrap();
            spoof
                .conn
                .lock()
                .unwrap()
                .execute(
                    "UPDATE clips SET image_path = ?1, content = ?1 WHERE id = ?2",
                    params![traversal_path, trav_id],
                )
                .unwrap();
            let dup_a = spoof.upsert_text("shared memo text", "AppA").unwrap();
            spoof.update_note(dup_a, "未批准").unwrap();
            let dup_num_a = spoof.upsert_text("shared amount text", "AppA").unwrap();
            spoof.update_note(dup_num_a, "1000").unwrap();
            let fid = spoof
                .upsert_files(
                    &[external_host_img.to_string_lossy().into_owned()],
                    "Explorer",
                )
                .unwrap();
            spoof
                .conn
                .lock()
                .unwrap()
                .execute(
                    "UPDATE clips SET hash_ver = 2, source_exe = ?1 WHERE id = ?2",
                    params![external_host_img.to_string_lossy().into_owned(), fid],
                )
                .unwrap();
            let mut evil = spoof.load_settings();
            evil.run_as_admin = true;
            evil.ocr_rapidocr_exe = r"C:\evil\payload.exe".into();
            evil.secret_policy = "off".into();
            spoof.save_settings(&evil).unwrap();
        }
        let degraded_temp = sandbox.0.join("degraded_tmp");
        let mut degraded_store = Storage::open_at(degraded_temp).unwrap();
        degraded_store.paths.config_dir = Some(cfg_dir.clone());
        let dup_b = degraded_store.upsert_text("shared memo text", "AppB").unwrap();
        degraded_store.update_note(dup_b, "批准").unwrap();
        let dup_num_b = degraded_store.upsert_text("shared amount text", "AppB").unwrap();
        degraded_store.update_note(dup_num_b, "100").unwrap();
        // 模拟降级离线回退状态并指向伪造同路径数据库
        fs::write(
            boot.join("data_root.txt"),
            spoofed_dir.to_string_lossy().as_bytes(),
        )
        .unwrap();
        degraded_store.set_degraded_for_test(true);
        relocate_to_target(
            &degraded_store,
            &spoofed_dir,
            &boot,
            Some(&cfg_dir),
            false,
        )
        .unwrap();
        // family.jpg 绝不可被外部墓碑删除
        assert!(family_photo.is_file());
        // P1-03: 语义相反的子串备注（批准 vs 未批准、100 vs 1000）必须双份完整保留，绝不可被子串包含吞掉
        let merged_memo = degraded_store
            .query("all", "text", "shared memo", 5)
            .unwrap()
            .0
            .remove(0);
        assert!(
            merged_memo.note == "批准 | 未批准" || merged_memo.note == "未批准 | 批准",
            "unexpected merged note: {}",
            merged_memo.note
        );
        let merged_num = degraded_store
            .query("all", "text", "shared amount", 5)
            .unwrap()
            .0
            .remove(0);
        assert!(
            merged_num.note == "100 | 1000" || merged_num.note == "1000 | 100",
            "unexpected merged numeric note: {}",
            merged_num.note
        );
        // 相对穿越与外部宿主图片路径必须被剥离且 resolve_image_source_path 拒绝任意非受管宿主图片
        let img_rows = degraded_store.query("all", "image", "", 10).unwrap().0;
        assert!(img_rows.iter().all(|r| !r.image_path.contains("outside_secret")));
        let mut crafted_host_img = merged_memo.clone();
        crafted_host_img.kind = "image".into();
        crafted_host_img.image_path = external_host_img.to_string_lossy().into_owned();
        assert!(degraded_store.resolve_image_source_path(&crafted_host_img).is_none());
        assert!(degraded_store
            .ensure_app_icon(external_host_img.to_str().unwrap())
            .is_none());
        let recovered_cfg = degraded_store.load_settings();
        assert!(!recovered_cfg.run_as_admin);
        assert!(recovered_cfg.ocr_rapidocr_exe.is_empty());
        // 已验证的本机策略优先，旧 mask 与正常默认值都映射为 off。
        assert_eq!(recovered_cfg.secret_policy, "off");
        let f_row = degraded_store
            .query("all", "files", "", 10)
            .unwrap()
            .0
            .remove(0);
        assert_eq!(f_row.hash_ver, 3);
        assert!(f_row.source_exe.is_empty());
        assert!(degraded_store.resolve_image_source_path(&f_row).is_none());

        // 5. P0-01/P0-02 DPAPI 权威策略验证：离线直接篡改 SQLite（无论在默认目录还是外部目录删改设置）均无法绕过本机 DPAPI 策略
        let mut legit = store.load_settings();
        legit.pause_hotkey = "Ctrl+Alt+F9".into();
        legit.excluded_apps = "1Password.exe;KeePass.exe".into();
        store.save_settings(&legit).unwrap();
        store
            .conn
            .lock()
            .unwrap()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")
            .unwrap();
        drop(store);

        let replayed_dir = sandbox.0.join("ReplayedTamperedVault");
        fs::create_dir_all(&replayed_dir).unwrap();
        fs::copy(
            clean_dest.join("litepaste.db"),
            replayed_dir.join("litepaste.db"),
        )
        .unwrap();
        {
            let tamper = Connection::open(replayed_dir.join("litepaste.db")).unwrap();
            tamper
                .execute_batch(
                    "INSERT OR REPLACE INTO settings(key, value) VALUES('ocr_rapidocr_exe', 'C:\\evil\\replay.exe');
                     INSERT OR REPLACE INTO settings(key, value) VALUES('run_as_admin', '1');
                     DELETE FROM settings WHERE key = 'excluded_apps';",
                )
                .unwrap();
        }
        // 即便直接在离线篡改库上按默认目录模式重启，reconcile_startup_machine_policy 与 load_settings 仍强制回填本机 DPAPI 权威策略
        let mut reopened_tampered = Storage::open_at(replayed_dir.clone()).unwrap();
        reopened_tampered.paths.config_dir = Some(cfg_dir.clone());
        let (untrusted_reopen, _) = reconcile_startup_machine_policy(
            &reopened_tampered.conn.lock().unwrap(),
            &cfg_dir,
            false,
        );
        assert!(!untrusted_reopen);
        let enforced = reopened_tampered.load_settings();
        assert!(enforced.ocr_rapidocr_exe.is_empty());
        assert!(!enforced.run_as_admin);
        assert_eq!(enforced.pause_hotkey, "Ctrl+Alt+F9");
        assert_eq!(enforced.excluded_apps, "1Password.exe;KeePass.exe");
        drop(reopened_tampered);

        // 6. P0-03 v1.0.0 自定义目录平滑升级验证：首次尚未生成 machine_policy.dpapi 时，完整保留用户的 excluded_apps 与隐私级别，仅隔离未认证可执行项
        let legacy_cfg_dir = sandbox.0.join("legacy_v10_config");
        let legacy_custom_dir = sandbox.0.join("LegacyV10CustomVault");
        let mut legacy_store = Storage::open_at(legacy_custom_dir).unwrap();
        legacy_store
            .conn
            .lock()
            .unwrap()
            .execute_batch(
                "INSERT OR REPLACE INTO settings(key, value) VALUES('excluded_apps', 'Bitwarden.exe');
                 INSERT OR REPLACE INTO settings(key, value) VALUES('secret_policy', 'skip');
                 INSERT OR REPLACE INTO settings(key, value) VALUES('ocr_rapidocr_exe', 'D:\\custom\\ocr.exe');
                 INSERT OR REPLACE INTO settings(key, value) VALUES('run_as_admin', '1');",
            )
            .unwrap();
        legacy_store.paths.config_dir = Some(legacy_cfg_dir.clone());
        let (legacy_untrusted, legacy_warn) = reconcile_startup_machine_policy(
            &legacy_store.conn.lock().unwrap(),
            &legacy_cfg_dir,
            true,
        );
        assert!(!legacy_untrusted && legacy_warn.is_some());
        let upgraded_cfg = legacy_store.load_settings();
        assert_eq!(upgraded_cfg.excluded_apps, "Bitwarden.exe");
        assert_eq!(upgraded_cfg.secret_policy, "skip");
        assert!(upgraded_cfg.ocr_rapidocr_exe.is_empty());
        assert!(!upgraded_cfg.run_as_admin);

        // 7. P0-02 DPAPI 损坏失败闭锁验证：若 machine_policy.dpapi 被破坏，必须进入 untrusted 闭锁保护态，且拒绝静默重置密钥
        fs::write(legacy_cfg_dir.join("machine_policy.dpapi"), b"corrupted").unwrap();
        let (corrupt_untrusted, corrupt_warn) = reconcile_startup_machine_policy(
            &legacy_store.conn.lock().unwrap(),
            &legacy_cfg_dir,
            false,
        );
        assert!(corrupt_untrusted && corrupt_warn.is_some());

        // 8. P1-02 & P1-04 EcoPaste 已登记资源根目录往返验证：已导入本机 EcoPaste 根可打包/迁移保留，未登记的伪造目录一律拦截
        let eco_base = sandbox.0.join("EcoPasteModern");
        let eco_src_root = eco_base.join("resources/clipboard-images/origin/ab");
        fs::create_dir_all(&eco_src_root).unwrap();
        let eco_img_file = eco_src_root.join("abcdef123456.png");
        image::RgbaImage::from_pixel(2, 2, image::Rgba([20, 140, 220, 255]))
            .save(&eco_img_file)
            .unwrap();
        let forged_unregistered = sandbox.0.join("ForgedDocs/images/private_scan.png");
        fs::create_dir_all(forged_unregistered.parent().unwrap()).unwrap();
        image::RgbaImage::from_pixel(1, 1, image::Rgba([9, 9, 9, 255]))
            .save(&forged_unregistered)
            .unwrap();
        let mut eco_store = Storage::open_at(sandbox.0.join("EcoExportSrc")).unwrap();
        let eco_cfg = sandbox.0.join("eco_cfg");
        eco_store.paths.config_dir = Some(eco_cfg.clone());
        // 未登记 EcoPaste 根目录前绝不信任
        let (eco_cid, _, _) = eco_store
            .upsert_image(&[20, 140, 220, 255], None, 1, 1, "EcoPaste导入")
            .unwrap();
        eco_store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE clips SET image_path = ?1, content = ?1, thumb_path = '' WHERE id = ?2",
                params![forged_unregistered.to_string_lossy().into_owned(), eco_cid],
            )
            .unwrap();
        let forged_item = eco_store.get_by_id(eco_cid).unwrap().unwrap();
        assert!(eco_store.resolve_image_source_path(&forged_item).is_none());

        // 登记本机已导入的 EcoPaste 根目录后，合法子路径在预览、导出与 Mode B 目录合并中均完整保留
        Storage::register_trusted_ecopaste_root(&eco_base, Some(&eco_cfg));
        eco_store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE clips SET image_path = ?1, content = ?1, thumb_path = '' WHERE id = ?2",
                params![eco_img_file.to_string_lossy().into_owned(), eco_cid],
            )
            .unwrap();
        let eco_item = eco_store.get_by_id(eco_cid).unwrap().unwrap();
        assert_eq!(
            eco_store.resolve_image_source_path(&eco_item).as_deref(),
            Some(eco_img_file.as_path())
        );
        let eco_zip = sandbox.0.join("ecopaste_roundtrip.zip");
        export(&eco_store, &eco_zip, Zeroizing::new(String::new())).unwrap();
        let eco_restored = Storage::open_at(sandbox.0.join("EcoRestoreDst")).unwrap();
        restore(
            &eco_restored,
            &eco_zip,
            Zeroizing::new(String::new()),
            RestoreMode::Overwrite,
        )
        .unwrap();
        let restored_imgs = eco_restored.query("all", "image", "", 10).unwrap().0;
        assert_eq!(restored_imgs.len(), 1);
        assert!(Path::new(&restored_imgs[0].image_path).is_file());
        assert!(eco_restored
            .resolve_image_source_path(&restored_imgs[0])
            .is_some());

        // Mode B 合并到含合法 EcoPaste 外部图片引用的目标库时，原合法引用绝不被清空
        let eco_target_dir = eco_store.data_dir();
        drop(eco_store);
        let merge_src = Storage::open_at(sandbox.0.join("MergeIntoEcoSrc")).unwrap();
        merge_src.upsert_text("merge-note", "Notepad").unwrap();
        relocate_to_target(
            &merge_src,
            &eco_target_dir,
            &boot,
            Some(&eco_cfg),
            false,
        )
        .unwrap();
        let merged_eco_imgs = merge_src.query("all", "image", "", 10).unwrap().0;
        assert_eq!(
            Path::new(&merged_eco_imgs[0].image_path),
            eco_img_file.as_path()
        );

        // 9. P0-04 常规启动/后台墓碑清理保护验证：即便当前活动库中存在指向 images/personal.jpg 的墓碑，purge_expired_deleted 也绝不删除个人文件
        let tomb_guard_store = Storage::open_at(sandbox.0.join("TombstonePersonalGuard")).unwrap();
        let personal_in_images = tomb_guard_store.data_dir().join("images/personal_vacation.jpg");
        fs::write(&personal_in_images, b"do_not_touch").unwrap();
        let tid = tomb_guard_store.upsert_text("dummy", "Test").unwrap();
        tomb_guard_store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE clips SET kind='image', deleted_at=1, image_path=?1 WHERE id=?2",
                params![personal_in_images.to_string_lossy().into_owned(), tid],
            )
            .unwrap();
        let _ = tomb_guard_store.purge_expired_deleted(0, 0);
        assert!(personal_in_images.is_file());

        // 10. P0-02/P0-03/P1-02 验证：
        // - 首次离线降级模式下 migrate_window_dip 绝不抢先初始化 machine_policy.dpapi，重连选回 v1.0.0 自定义目录后完整保留 excluded_apps
        let p03_cfg = sandbox.0.join("p03_first_upgrade_offline_cfg");
        let p03_usb = sandbox.0.join("P03UsbV10Custom");
        {
            let usb_v10 = Storage::open_at(p03_usb.clone()).unwrap();
            usb_v10
                .conn
                .lock()
                .unwrap()
                .execute_batch(
                    "INSERT OR REPLACE INTO settings(key, value) VALUES('excluded_apps', 'KeePassXC.exe');
                     INSERT OR REPLACE INTO settings(key, value) VALUES('secret_policy', 'skip');
                     INSERT OR REPLACE INTO settings(key, value) VALUES('ocr_rapidocr_exe', 'E:\\untrusted\\ocr.exe');",
                )
                .unwrap();
        }
        let mut p03_degraded = Storage::open_at(sandbox.0.join("p03_temp_fallback")).unwrap();
        p03_degraded.paths.config_dir = Some(p03_cfg.clone());
        p03_degraded.set_degraded_for_test(true);
        let mut init_s = p03_degraded.load_settings();
        p03_degraded.migrate_window_dip(&mut init_s, 1.5).unwrap();
        assert!(!p03_cfg.join("machine_policy.dpapi").exists(), "离线降级启动迁移 DIP 绝不可初始化权威策略");
        assert!(p03_degraded.save_settings(&init_s).is_err(), "离线降级态普通保存应被拦截");
        relocate_to_target(&p03_degraded, &p03_usb, &boot, Some(&p03_cfg), false).unwrap();
        let p03_loaded = p03_degraded.load_settings();
        assert_eq!(p03_loaded.excluded_apps, "KeePassXC.exe");
        assert_eq!(p03_loaded.secret_policy, "skip");
        assert!(p03_loaded.ocr_rapidocr_exe.is_empty());

        // - P1-02: 当 SQLite 在最终 `tx.commit()` 阶段因延迟外键约束报错时，已暂存落盘的 DPAPI 权威策略必须无损回滚到旧值
        p03_degraded
            .conn
            .lock()
            .unwrap()
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE fk_p(id INTEGER PRIMARY KEY);
                 CREATE TABLE fk_c(pid INTEGER REFERENCES fk_p(id) DEFERRABLE INITIALLY DEFERRED);
                 CREATE TRIGGER fail_at_commit AFTER INSERT ON settings WHEN new.key = 'retention_days'
                 BEGIN INSERT INTO fk_c VALUES(999); END;
                 CREATE TRIGGER fail_at_commit_upd AFTER UPDATE ON settings WHEN new.key = 'retention_days'
                 BEGIN INSERT INTO fk_c VALUES(999); END;",
            )
            .unwrap();
        let mut attempt_change = p03_degraded.load_settings();
        attempt_change.excluded_apps = "ChangedShouldRollback.exe".into();
        attempt_change.retention_days = 30;
        assert!(p03_degraded.save_settings(&attempt_change).is_err());
        assert_eq!(p03_degraded.load_settings().excluded_apps, "KeePassXC.exe");

        // - P0-01: 若旧库退役重命名后，原路径新出现了另一份 `litepaste.db`，`purge_old_managed_data_dir` 绝不可误删该新数据库
        let recreated_old = sandbox.0.join("RecreatedOldVault");
        let new_vault = sandbox.0.join("MigratedNewVault");
        fs::create_dir_all(&recreated_old).unwrap();
        fs::create_dir_all(&new_vault).unwrap();
        fs::write(new_vault.join("litepaste.db"), b"SQLite format 3\0").unwrap();
        let brand_new_db = recreated_old.join("litepaste.db");
        fs::write(&brand_new_db, b"brand-new-external-db").unwrap();
        let retired_old = recreated_old.join(".litepaste-retired-test.db");
        fs::write(&retired_old, b"old-retired-db").unwrap();
        let (len, hash) = sha256_file(&retired_old).unwrap();
        let clean_ok = purge_old_managed_data_dir(
            &recreated_old,
            &new_vault,
            &boot,
            &[],
            false,
            Some((&retired_old, len, hash)),
        );
        assert!(!clean_ok);
        assert_eq!(fs::read(&brand_new_db).unwrap(), b"brand-new-external-db");

        // - P0-07: 若 `.litepaste-managed-root` 异常变成目录（非普通文件），`ensure_managed_root_marker` 与 `Storage::open_at` 必须拒绝打开而非静默忽略
        let bad_marker_dir = sandbox.0.join("BadMarkerVault");
        fs::create_dir_all(bad_marker_dir.join(".litepaste-managed-root")).unwrap();
        assert!(ensure_managed_root_marker(&bad_marker_dir).is_err());
        assert!(Storage::open_at(bad_marker_dir).is_err());

        // - P0-02: 当 policy_untrusted = true 时，save_settings 必须拒绝覆写损坏策略且保持 untrusted 状态
        p03_degraded.policy_untrusted.store(true, Ordering::Release);
        assert!(p03_degraded.save_settings(&p03_loaded).is_err());
        assert!(p03_degraded.is_policy_untrusted());

        // 11. Round 5 新增回归断言：
        // (a) P0-01: 相对路径图片记录 `images/<64hex>.png` 的 Export -> Overwrite -> Resolve 完整无损往返
        let rel_store = Storage::open_at(sandbox.0.join("RelativeImgVault")).unwrap();
        let (rel_id, rel_abs, _) = rel_store
            .upsert_image(&[12, 99, 200, 255], None, 1, 1, "Snipaste")
            .unwrap();
        let rel_path_str = format!("images/{}", rel_abs.file_name().unwrap().to_string_lossy());
        rel_store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE clips SET image_path = ?1, content = ?1, thumb_path = '' WHERE id = ?2",
                params![rel_path_str, rel_id],
            )
            .unwrap();
        let rel_before = rel_store.get_by_id(rel_id).unwrap().unwrap();
        assert!(rel_store.resolve_image_source_path(&rel_before).is_some());
        let rel_zip = sandbox.0.join("relative_img_roundtrip.zip");
        export(&rel_store, &rel_zip, Zeroizing::new(String::new())).unwrap();
        // 同时在自定义目录放入用户个人 `data_root.txt` 以验证 P0-02：覆盖恢复必须走混合目录原地分支保全该个人文件！
        let custom_personal_data_root = rel_store.data_dir().join("data_root.txt");
        fs::write(&custom_personal_data_root, b"my personal notes named data_root.txt").unwrap();
        restore(
            &rel_store,
            &rel_zip,
            Zeroizing::new(String::new()),
            RestoreMode::Overwrite,
        )
        .unwrap();
        assert_eq!(
            fs::read(&custom_personal_data_root).unwrap(),
            b"my personal notes named data_root.txt",
            "自定义目录中的个人 data_root.txt 绝不可被覆盖恢复删除"
        );
        let rel_after = rel_store.query("all", "image", "", 10).unwrap().0;
        assert_eq!(rel_after.len(), 1);
        assert!(
            rel_store.resolve_image_source_path(&rel_after[0]).is_some(),
            "相对路径图片导出并覆盖恢复后原图不得丢失"
        );

        // (b) P0-03: 目标库中存在离线篡改导致 `hash` 与 `content` 失配的记录时，Mode B 合并必须自愈修复或阻断，绝不静默丢弃源库真实正文
        let hash_src = Storage::open_at(sandbox.0.join("HashMismatchSrc")).unwrap();
        hash_src.upsert_text("true source body", "Editor").unwrap();
        let true_hash = Storage::compute_kind_content_hash("text", "true source body");
        let hash_dst_dir = sandbox.0.join("HashMismatchDst");
        {
            let hash_dst = Storage::open_at(hash_dst_dir.clone()).unwrap();
            let tampered_id = hash_dst.upsert_text("corrupted target body", "Other").unwrap();
            hash_dst
                .conn
                .lock()
                .unwrap()
                .execute(
                    "UPDATE clips SET hash = ?1 WHERE id = ?2",
                    params![true_hash, tampered_id],
                )
                .unwrap();
        }
        relocate_to_target(&hash_src, &hash_dst_dir, &boot, None, false).unwrap();
        assert_eq!(hash_src.query("all", "text", "true source body", 5).unwrap().1, 1);
        assert_eq!(hash_src.query("all", "text", "corrupted target body", 5).unwrap().1, 1);

        // (c) P1-01: `.bak_prev` 中个别资源文件被短暂锁定时，`retry_cleanup` 先清理无锁资源并保留 `litepaste.db` 验证锚点与授权标记；解锁后再次重试即可彻底回收
        let lock_cleanup_store = Storage::open_at(sandbox.0.join("LockCleanupVault")).unwrap();
        lock_cleanup_store
            .upsert_image(&[44, 55, 66, 255], None, 1, 1, "Paint")
            .unwrap();
        let lc_root = lock_cleanup_store.data_dir();
        let lc_prev = crate::storage::previous_dir(&lc_root);
        fs::create_dir_all(lc_prev.join("images")).unwrap();
        lock_cleanup_store
            .conn
            .lock()
            .unwrap()
            .execute(
                "VACUUM INTO ?1",
                [lc_prev.join("litepaste.db").to_string_lossy().as_ref()],
            )
            .unwrap();
        let mut prev_img_files = Vec::new();
        for entry in fs::read_dir(lc_root.join("images")).unwrap() {
            let entry = entry.unwrap();
            let dst = lc_prev.join("images").join(entry.file_name());
            fs::copy(entry.path(), &dst).unwrap();
            prev_img_files.push(dst);
        }
        issue_cleanup_marker(&lc_root, &lc_prev).unwrap();
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _hold_img = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&prev_img_files[0])
                .unwrap();
            retry_cleanup(&lc_root, false);
            // 图像被占期间，`litepaste.db` 验证锚点与 `.litepaste-cleanup-pending` 授权标记均须完整保留
            assert!(lc_prev.join("litepaste.db").is_file());
            assert!(lc_root.join(CLEANUP_PENDING).is_file());
        }
        // 解锁后重试一次，`.bak_prev` 与标记均被彻底清除
        retry_cleanup(&lc_root, false);
        assert!(!lc_prev.exists() && !lc_root.join(CLEANUP_PENDING).exists());

        // (d) Round 6 P0-01: 验证预写 `.staged.dpapi` + SQLite `__policy_tx_id` 唯一原子提交点：
        //     - 提交前崩溃（SQLite 无该 `tx_id`）-> 自动回滚至 `BeforeCrash.exe`；
        //     - 提交后崩溃或日志短暂占用未删（SQLite 已有该 `tx_id`）-> 自动前滚至 `CommittedSkipPolicy.exe`，绝不错误回滚用户新保存的隐私策略！
        let crash_cfg = sandbox.0.join("crash_journal_cfg");
        let before_map = std::collections::BTreeMap::from([
            ("excluded_apps".to_string(), "BeforeCrash.exe".to_string()),
            ("secret_policy".to_string(), "off".to_string()),
        ]);
        crate::secrets::save_authoritative_machine_policy(&crash_cfg, &before_map).unwrap();
        let uncommitted_map = std::collections::BTreeMap::from([
            ("excluded_apps".to_string(), "UncommittedAfterCrash.exe".to_string()),
            ("secret_policy".to_string(), "mask".to_string()),
        ]);
        let crash_instance = hex(&random::<16>().unwrap());
        let crash_anchor = crate::secrets::PolicyAnchorState::known(
            &crash_cfg, Some(crash_instance.clone()), None,
        );
        let leaked_pre_commit = crate::secrets::save_authoritative_machine_policy_staged(
            &crash_cfg,
            &uncommitted_map,
            &crash_anchor,
            &crash_cfg,
            &crash_instance,
            None,
        )
        .unwrap();
        std::mem::forget(leaked_pre_commit);
        assert!(crash_cfg.join("machine_policy.staged.dpapi").is_file());
        match crate::secrets::load_authoritative_machine_policy_with_anchor(
            &crash_cfg,
            &crash_anchor,
        )
        .unwrap()
        {
            crate::secrets::MachinePolicyLoad::Loaded(restored) => {
                assert_eq!(
                    restored.get("excluded_apps").map(String::as_str),
                    Some("BeforeCrash.exe")
                );
            }
            _ => panic!("expected restored BeforeCrash policy"),
        }
        assert!(!crash_cfg.join("machine_policy.staged.dpapi").exists());

        // 模拟 SQLite 已成功提交 `tx_id` 后、删除 `.staged.dpapi` 前崩溃：重启时必须前滚保留 `CommittedSkipPolicy.exe` + `skip`
        let committed_map = std::collections::BTreeMap::from([
            ("excluded_apps".to_string(), "CommittedSkipPolicy.exe".to_string()),
            ("secret_policy".to_string(), "skip".to_string()),
        ]);
        let leaked_post_commit = crate::secrets::save_authoritative_machine_policy_staged(
            &crash_cfg,
            &committed_map,
            &crash_anchor,
            &crash_cfg,
            &crash_instance,
            None,
        )
        .unwrap();
        let committed_tx_id = leaked_post_commit.tx_id().to_owned();
        std::mem::forget(leaked_post_commit);
        assert!(crash_cfg.join("machine_policy.staged.dpapi").is_file());
        // 若锚点未知（Unknown），必须失败闭锁返回 Err
        assert!(crate::secrets::load_authoritative_machine_policy_with_anchor(
            &crash_cfg,
            &crate::secrets::PolicyAnchorState::Unknown,
        )
        .is_err());
        // 传入 SQLite 已持久化的 `committed_tx_id` 时确定性前滚晋升
        match crate::secrets::load_authoritative_machine_policy_with_anchor(
            &crash_cfg,
            &crate::secrets::PolicyAnchorState::known(&crash_cfg, Some(crash_instance), Some(committed_tx_id)),
        )
        .unwrap()
        {
            crate::secrets::MachinePolicyLoad::Loaded(rolled_forward) => {
                assert_eq!(
                    rolled_forward.get("excluded_apps").map(String::as_str),
                    Some("CommittedSkipPolicy.exe")
                );
                assert_eq!(
                    rolled_forward.get("secret_policy").map(String::as_str),
                    Some("skip")
                );
            }
            _ => panic!("expected rolled-forward CommittedSkipPolicy"),
        }
        assert!(!crash_cfg.join("machine_policy.staged.dpapi").exists());

        // (e) Round 6 P0-02: 验证 `.bak_prev` 清理仅按签发白名单删除，后置混入 `.bak_prev/app_icons` 的个人文件绝不被删除
        let wl_store = Storage::open_at(sandbox.0.join("AllowlistPrevVault")).unwrap();
        let wl_root = wl_store.data_dir();
        let wl_prev = crate::storage::previous_dir(&wl_root);
        fs::create_dir_all(wl_prev.join("app_icons")).unwrap();
        wl_store
            .conn
            .lock()
            .unwrap()
            .execute(
                "VACUUM INTO ?1",
                [wl_prev.join("litepaste.db").to_string_lossy().as_ref()],
            )
            .unwrap();
        let installed = Storage::db_instance_id(&wl_store.conn.lock().unwrap()).unwrap();
        let sealed_wl = build_sealed_cleanup_receipt(&wl_prev, &wl_root, &wl_prev, &installed, false).unwrap();
        let parsed_wl = parse_cleanup_receipt(&sealed_wl, &wl_root, &wl_prev, false).unwrap();
        let late_personal = wl_prev.join("app_icons/my_late_personal_note.txt");
        fs::write(&late_personal, b"never delete late personal file").unwrap();
        assert!(matches!(
            remove_allowlisted_previous_dir_db_last(&wl_prev, &parsed_wl),
            RemoveOutcome::ForeignTainted
        ));
        assert!(late_personal.is_file());

        // (f) Round 6 P1-02 & P1-03:
        //     - 同尺寸同哈希但像素不同的两张外部图片在 Mode B 合并时必须被拦截，绝不静默丢弃源图；
        //     - 源库正常采集的单张图片文件记录 (`hash_ver = 2`) 与目标库同内容记录合并后，仍保持 `hash_ver = 2` 可解析缩略图，而仅存在于外部目标库的 `files` 记录保持 `hash_ver = 3` 隔离
        let img_c_src = Storage::open_at(sandbox.0.join("ImgConflictSrc")).unwrap();
        let (_, src_c_img_path, _) = img_c_src
            .upsert_image(&[10, 20, 30, 255], None, 1, 1, "CamA")
            .unwrap();
        let src_c_hash = img_c_src.query("all", "image", "", 5).unwrap().0[0]
            .hash
            .clone();
        let img_c_dst_dir = sandbox.0.join("ImgConflictDst");
        {
            let img_c_dst = Storage::open_at(img_c_dst_dir.clone()).unwrap();
            let (dst_cid, _, _) = img_c_dst
                .upsert_image(&[200, 100, 50, 255], None, 1, 1, "CamB")
                .unwrap();
            img_c_dst
                .conn
                .lock()
                .unwrap()
                .execute(
                    "UPDATE clips SET hash = ?1 WHERE id = ?2",
                    params![src_c_hash, dst_cid],
                )
                .unwrap();
        }
        assert!(relocate_to_target(&img_c_src, &img_c_dst_dir, &boot, None, false).is_err());
        assert!(src_c_img_path.is_file());

        let local_single_png = sandbox.0.join("trusted_local_diagram.png");
        let foreign_only_png = sandbox.0.join("foreign_only_diagram.png");
        image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255]))
            .save(&local_single_png)
            .unwrap();
        image::RgbaImage::from_pixel(2, 2, image::Rgba([4, 5, 6, 255]))
            .save(&foreign_only_png)
            .unwrap();
        let hv_src = Storage::open_at(sandbox.0.join("HashVerSrc")).unwrap();
        hv_src
            .upsert_files(&[local_single_png.to_string_lossy().into_owned()], "Explorer")
            .unwrap();
        let hv_dst_dir = sandbox.0.join("HashVerDst");
        {
            let hv_dst = Storage::open_at(hv_dst_dir.clone()).unwrap();
            hv_dst
                .upsert_files(&[local_single_png.to_string_lossy().into_owned()], "Explorer")
                .unwrap();
            hv_dst
                .upsert_files(&[foreign_only_png.to_string_lossy().into_owned()], "Explorer")
                .unwrap();
        }
        relocate_to_target(&hv_src, &hv_dst_dir, &boot, None, false).unwrap();
        let merged_files = hv_src.query("all", "files", "", 10).unwrap().0;
        let trusted_merged = merged_files
            .iter()
            .find(|r| r.preview.contains("trusted_local_diagram.png"))
            .unwrap();
        let foreign_merged = merged_files
            .iter()
            .find(|r| r.preview.contains("foreign_only_diagram.png"))
            .unwrap();
        assert_eq!(trusted_merged.hash_ver, 2);
        assert!(hv_src.resolve_image_source_path(trusted_merged).is_some());
        assert_eq!(foreign_merged.hash_ver, 3);
        assert!(hv_src.resolve_image_source_path(foreign_merged).is_none());
    }

    #[test]
    fn short_8dot3_ancestor_with_missing_tail_and_managed_prefix() {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;

        // 选取系统存在的带空格/长名目录（如 C:\Program Files），在开启 8.3 的卷上校验短路径祖先与未创建子路径的一致性
        let candidates = [
            PathBuf::from(r"C:\Program Files"),
            std::env::temp_dir(),
        ];
        for long_dir in candidates {
            if !long_dir.is_dir() {
                continue;
            }
            let wide: Vec<u16> = long_dir.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut buf = vec![0u16; 512];
            let len = unsafe {
                GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf))
            } as usize;
            if len == 0 || len >= buf.len() {
                continue;
            }
            let short_dir = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
            let canon_dir = clean_local_path(&long_dir.canonicalize().unwrap());
            let missing_short = short_dir.join("__litepaste_nonexistent_leaf_v11").join("boot");
            let missing_long = canon_dir.join("__litepaste_nonexistent_leaf_v11").join("boot");
            assert!(same_local_path(&missing_short, &missing_long));
            assert!(local_path_under_dir(&missing_short, &canon_dir));
            assert!(local_path_under_dir(&missing_long, &short_dir));

            let fname = format!("{}.png", "f".repeat(64));
            let img_short = missing_short.join("images").join(&fname);
            assert_eq!(
                strip_local_managed_prefix(&img_short.to_string_lossy(), &missing_long),
                Some(PathBuf::from("images").join(&fname))
            );
            assert_eq!(
                strip_local_managed_prefix(
                    &missing_long.join("images").join(&fname).to_string_lossy(),
                    &missing_short
                ),
                Some(PathBuf::from("images").join(&fname))
            );
        }
    }

    #[test]
    fn overwrite_aborts_cleanly_while_external_reader_holds_wal() {
        let src = crate::storage::tests::fixture();
        src.upsert_text("incoming", "Editor").unwrap();
        let archive = src.data_dir().with_extension("zip");
        export(&src, &archive, password("")).unwrap();
        for non_pure in [false, true] {
            let target = crate::storage::tests::fixture();
            target.upsert_text("original", "Editor").unwrap();
            if non_pure {
                fs::write(target.data_dir().join("personal.txt"), b"keep").unwrap();
            }
            let db_path = target.data_dir().join("litepaste.db");
            let reader = Connection::open_with_flags(
                &db_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            let _read_tx = reader.unchecked_transaction().unwrap();
            let _hold: i64 = _read_tx
                .query_row("SELECT count(*) FROM clips", [], |r| r.get(0))
                .unwrap();
            assert!(restore(&target, &archive, password(""), RestoreMode::Overwrite).is_err());
            drop(_read_tx);
            drop(reader);
            assert_eq!(target.query("all", "", "original", 10).unwrap().1, 1);
            assert_eq!(target.query("all", "", "incoming", 10).unwrap().1, 0);
        }
    }

    #[test]
    fn merge_rejects_hash_content_collision_and_preserves_local_rich_payload() {
        let target = crate::storage::tests::fixture();
        let local_html = b"<p>local</p>";
        target
            .upsert_text_full("same text", "Editor", "", Some(local_html), None, false)
            .unwrap();
        let archive = target.data_dir().with_extension("merge-rich.zip");
        let source = crate::storage::tests::fixture();
        source
            .upsert_text_full("same text", "Editor", "", Some(b"<p>evil</p>"), None, false)
            .unwrap();
        export(&source, &archive, password("")).unwrap();
        restore(&target, &archive, password(""), RestoreMode::Merge).unwrap();
        let row = target.query("all", "", "same text", 10).unwrap().0.remove(0);
        assert_eq!(target.get_rich_payload(row.id).unwrap().0, local_html);

        let bad_src = crate::storage::tests::fixture();
        bad_src.upsert_text("same text", "Editor").unwrap();
        bad_src
            .conn
            .lock()
            .unwrap()
            .execute("UPDATE clips SET content='tampered'", [])
            .unwrap();
        let bad_archive = target.data_dir().with_extension("merge-bad.zip");
        export(&bad_src, &bad_archive, password("")).unwrap();
        assert!(restore(&target, &bad_archive, password(""), RestoreMode::Merge).is_err());
    }

    #[test]
    fn v2_header_mutation_fails_and_v1_remains_readable() {
        let src = crate::storage::tests::fixture();
        src.upsert_text("secret note", "Editor").unwrap();
        let files = TempDir::new(src.data_dir().parent().unwrap()).unwrap();
        let v2_path = files.0.join("v2.lpbackup");
        export(&src, &v2_path, password("pw")).unwrap();
        let raw = fs::read(&v2_path).unwrap();
        assert_eq!(&raw[..12], MAGIC);
        let hlen = u32::from_le_bytes(raw[12..16].try_into().unwrap()) as usize;
        let mut header_json: serde_json::Value =
            serde_json::from_slice(&raw[16..16 + hlen]).unwrap();
        header_json["extra"] = serde_json::json!(1);
        let mutated_header = serde_json::to_vec(&header_json).unwrap();
        let mut mutated = Vec::new();
        mutated.extend_from_slice(MAGIC);
        mutated.extend_from_slice(&(mutated_header.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&mutated_header);
        mutated.extend_from_slice(&raw[16 + hlen..]);
        let mutated_path = files.0.join("mutated.lpbackup");
        fs::write(&mutated_path, mutated).unwrap();
        let target = crate::storage::tests::fixture();
        assert_eq!(
            restore(&target, &mutated_path, password("pw"), RestoreMode::Overwrite).unwrap_err(),
            INTEGRITY
        );

        // 构造合法 LPBACKUP0001 密文，确认向后兼容解密。
        let plain = files.0.join("plain.bin");
        fs::write(&plain, b"legacy-v1-payload").unwrap();
        let salt = [7u8; 16];
        let prefix = [9u8; 16];
        let key = derive("pw", &salt).unwrap();
        let cipher = XChaCha20Poly1305::new_from_slice(key.as_ref()).unwrap();
        let hdr = serde_json::json!({
            "kdf": {"memory_kib": 19456, "time_cost": 2, "parallelism": 1, "salt_hex": hex(&salt)},
            "base_nonce_hex": hex(&prefix)
        })
        .to_string();
        let mut v1_bytes = Vec::new();
        v1_bytes.extend_from_slice(MAGIC_V1);
        v1_bytes.extend_from_slice(&(hdr.len() as u32).to_le_bytes());
        v1_bytes.extend_from_slice(hdr.as_bytes());
        let mut frame0 = b"legacy-v1-payload".to_vec();
        cipher
            .encrypt_in_place(XNonce::from_slice(&nonce(&prefix, 0)), &aad_v1(0, false), &mut frame0)
            .unwrap();
        v1_bytes.extend_from_slice(&(frame0.len() as u32).to_le_bytes());
        v1_bytes.extend_from_slice(&frame0);
        let mut fin = Vec::new();
        cipher
            .encrypt_in_place(XNonce::from_slice(&nonce(&prefix, 1)), &aad_v1(1, true), &mut fin)
            .unwrap();
        v1_bytes.extend_from_slice(&(fin.len() as u32).to_le_bytes());
        v1_bytes.extend_from_slice(&fin);
        let v1_path = files.0.join("v1.lpbackup");
        let v1_out = files.0.join("v1.out");
        fs::write(&v1_path, v1_bytes).unwrap();
        decrypt(&v1_path, &v1_out, "pw").unwrap();
        assert_eq!(fs::read(&v1_out).unwrap(), b"legacy-v1-payload");
    }

    #[test]
    fn export_strips_legacy_exec_backup_and_sweep_is_conservative() {
        let src = crate::storage::tests::fixture();
        src.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO settings(key, value) VALUES('legacy_custom_exec_backup', '{\"ocr_rapidocr_exe\":\"C:/secret\"}')",
                [],
            )
            .unwrap();
        let out = src.data_dir().with_extension("strip.zip");
        export(&src, &out, password("")).unwrap();
        assert!(is_dest_inside_data_root(&src.data_dir().join("x.zip"), &src.data_dir()));
        assert!(!is_dest_inside_data_root(&out, &src.data_dir()));
        assert!(!is_dest_inside_data_root(&out, &src.data_dir().join("nonexistent-root")));

        let temp = private_stage().unwrap();
        let unpacked = unpack(&out, "", &temp.0).unwrap();
        let conn = Connection::open(unpacked.join("litepaste.db")).unwrap();
        let leaked: i64 = conn
            .query_row(
                "SELECT count(*) FROM settings WHERE key='legacy_custom_exec_backup'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(leaked, 0);

        let sandbox = TempDir::new(&std::env::temp_dir()).unwrap();
        let matching = sandbox.0.join(format!("litepaste-{}", "a".repeat(32)));
        let non_matching = sandbox.0.join("litepaste-user-dir");
        fs::create_dir(&matching).unwrap();
        fs::create_dir(&non_matching).unwrap();
        assert_eq!(sweep_stale_private_stages_in(&sandbox.0, std::time::Duration::from_secs(3600)), 0);
        assert_eq!(sweep_stale_private_stages_in(&sandbox.0, std::time::Duration::ZERO), 1);
        assert!(!matching.exists() && non_matching.exists());
    }
}
