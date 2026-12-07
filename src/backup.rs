use std::fs::{self,File};
use std::io::{Read,Write,BufReader,BufWriter};
use std::path::{Path,PathBuf};
use std::sync::{Mutex,atomic::{AtomicU64,Ordering}};
use argon2::{Algorithm,Argon2,Params,Version};
use chacha20poly1305::{XChaCha20Poly1305,XNonce,KeyInit,aead::AeadInPlace};
use zeroize::Zeroizing;
use rusqlite::{Connection,params};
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
fn copy_stream(input:&mut impl Read,out:&mut impl Write)->Result<(),String> {let mut buf=[0;FRAME];loop {let n=input.read(&mut buf).map_err(error)?;if n==0 {break;}out.write_all(&buf[..n]).map_err(error)?;}Ok(())}
fn copy_tree(src:&Path,dest:&Path)->Result<(),String> {
    fs::create_dir_all(dest).map_err(error)?;if !src.exists(){return Ok(());}
    for entry in fs::read_dir(src).map_err(error)? {let entry=entry.map_err(error)?;let t=entry.file_type().map_err(error)?;if !t.is_file(){return Err("数据目录中含非普通文件".into());}let target=dest.join(entry.file_name());if !target.exists(){fs::copy(entry.path(),target).map_err(error)?;}}
    Ok(())
}
fn snapshot(storage:&Storage,path:&Path)->Result<(),String> {storage.conn.lock().map_err(error)?.execute("VACUUM INTO ?1",[path.to_string_lossy().as_ref()]).map_err(error)?;Ok(())}
fn remap_paths(conn:&Connection,root:&Path)->Result<(),String> {
    for column in ["image_path","thumb_path","source_exe"] {
        let mut stmt=conn.prepare(&format!("SELECT id,{column} FROM clips WHERE {column}!=''")).map_err(error)?;
        let mut rows=stmt.query([]).map_err(error)?;
        while let Some(row)=rows.next().map_err(error)? {let id:i64=row.get(0).map_err(error)?;let p:String=row.get(1).map_err(error)?;
            if p.starts_with("images/")||p.starts_with("app_icons/") {let relative=Path::new(&p);if relative.components().any(|c|!matches!(c,std::path::Component::Normal(_))) {return Err("备份资源路径无效".into());}conn.execute(&format!("UPDATE clips SET {column}=?1 WHERE id=?2"),params![root.join(relative).to_string_lossy(),id]).map_err(error)?;}
        }
    }
    conn.execute("UPDATE clips SET content=image_path WHERE kind='image' AND image_path!=''",[]).map_err(error)?;Ok(())
}
fn replace_file(src:&Path,dest:&Path)->Result<(),String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MoveFileExW,MOVEFILE_REPLACE_EXISTING,MOVEFILE_WRITE_THROUGH};
    let a:Vec<u16>=src.as_os_str().encode_wide().chain(Some(0)).collect();let b:Vec<u16>=dest.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {MoveFileExW(windows::core::PCWSTR(a.as_ptr()),windows::core::PCWSTR(b.as_ptr()),MOVEFILE_REPLACE_EXISTING|MOVEFILE_WRITE_THROUGH)}.map_err(error)
}
pub fn export(storage:&Storage,dest:&Path,password:Zeroizing<String>)->Result<(),String> {
    let _files=storage.file_gate.lock().map_err(error)?;
    if dest.parent().and_then(|p|p.canonicalize().ok()).is_some_and(|p|p.starts_with(storage.data_dir().canonicalize().unwrap_or_default())) {return Err("请将备份保存到数据目录之外".into());}
    let temp=TempDir::new(dest.parent().ok_or("备份目标目录无效")?)?;let db=temp.0.join("snapshot.db");snapshot(storage,&db)?;
    let conn=Connection::open(&db).map_err(error)?;
    let zip_path=temp.0.join("plain.zip");let mut zip=zip::ZipWriter::new(BufWriter::new(File::create(&zip_path).map_err(error)?));
    let options=zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut written=std::collections::HashSet::new();
    for column in ["image_path","thumb_path","source_exe"] {
        let mut stmt=conn.prepare(&format!("SELECT id,{column} FROM clips WHERE {column}!=''")).map_err(error)?;let mut rows=stmt.query([]).map_err(error)?;
        while let Some(row)=rows.next().map_err(error)? {
            let id:i64=row.get(0).map_err(error)?;let p:String=row.get(1).map_err(error)?;let mut path=PathBuf::from(&p);let icon=column=="source_exe";
            let native_exe=icon && !path.extension().is_some_and(|e|e.eq_ignore_ascii_case("png"));
            if native_exe {path=storage.data_dir().join("app_icons").join(format!("app_{}.png",&hex(&Sha256::digest(p.to_lowercase().as_bytes()))[..24]));}
            if !path.is_file(){continue;}
            let folder=if icon {"app_icons"}else{"images"};
            let name=if native_exe || path.parent()==Some(storage.data_dir().join(folder).as_path()) {format!("{folder}/{}",path.file_name().unwrap().to_string_lossy())} else {format!("{}/{}.{}",if icon {"app_icons"}else{"images"},hex(&Sha256::digest(p.as_bytes())),path.extension().and_then(|s|s.to_str()).unwrap_or("bin"))};
            if written.insert(name.clone()) {zip.start_file(&name,options).map_err(error)?;copy_stream(&mut File::open(&path).map_err(error)?,&mut zip)?;}
            if !native_exe {conn.execute(&format!("UPDATE clips SET {column}=?1 WHERE id=?2"),params![name,id]).map_err(error)?;}
        }
    }
    conn.execute("UPDATE clips SET content=image_path WHERE kind='image'",[]).map_err(error)?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;").map_err(error)?;drop(conn);
    zip.start_file("manifest.json",options).map_err(error)?;zip.write_all(br#"{"format":1,"application":"LitePaste"}"#).map_err(error)?;
    zip.start_file("db/litepaste.db",options).map_err(error)?;copy_stream(&mut File::open(db).map_err(error)?,&mut zip)?;zip.finish().map_err(error)?.flush().map_err(error)?;
    let complete=temp.0.join("complete.lpbackup");if password.is_empty(){fs::rename(&zip_path,&complete).map_err(error)?;}else{encrypt(&zip_path,&complete,&password)?;}
    // 只在全部写入成功后替换用户选择的备份文件。
    replace_file(&complete,dest)
}
fn unpack(src:&Path,password:&str,temp:&Path)->Result<PathBuf,String> {
    let mut prefix=[0;4];File::open(src).map_err(error)?.read_exact(&mut prefix).map_err(|_|INTEGRITY)?;
    let decrypted=temp.join("decrypted.zip");let zip_path=if &prefix==b"PK\x03\x04" {src} else {decrypt(src,&decrypted,password)?;&decrypted};
    let mut zip=zip::ZipArchive::new(BufReader::new(File::open(zip_path).map_err(error)?)).map_err(|_|INTEGRITY)?;
    let root=temp.join("unpacked");fs::create_dir(&root).map_err(error)?;
    for i in 0..zip.len() {
        let mut entry=zip.by_index(i).map_err(|_|INTEGRITY)?;let p=entry.enclosed_name().ok_or("备份包含不安全路径")?;
        if entry.is_dir(){continue;}
    if entry.unix_mode().is_some_and(|m|m&0o170000==0o120000){return Err("备份不允许符号链接".into());}
        let name=p.to_string_lossy();if name!="manifest.json"&&name!="db/litepaste.db"&&!name.starts_with("images/")&&!name.starts_with("app_icons/"){return Err("备份包含未知文件".into());}
        let dest=root.join(&p);fs::create_dir_all(dest.parent().unwrap()).map_err(error)?;let mut file=fs::OpenOptions::new().write(true).create_new(true).open(dest).map_err(error)?;copy_stream(&mut entry,&mut file)?;
    }
    let manifest:serde_json::Value=serde_json::from_reader(File::open(root.join("manifest.json")).map_err(error)?.take(8192)).map_err(error)?;
    if manifest["format"]!=1||manifest["application"]!="LitePaste" {return Err("不支持的备份格式".into());}
    let conn=Connection::open_with_flags(root.join("db/litepaste.db"),rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(error)?;
    let check:String=conn.query_row("PRAGMA quick_check",[],|r|r.get(0)).map_err(error)?;if check!="ok"{return Err(INTEGRITY.into());}drop(conn);
    fs::rename(root.join("db/litepaste.db"),root.join("litepaste.db")).map_err(error)?;
    // 在临时目录完成旧版本迁移，不改动当前数据库。
    drop(Storage::open_at(root.clone())?);Ok(root)
}
#[derive(Clone,Copy)] pub enum RestoreMode { Merge, Overwrite }
pub fn restore(storage:&Storage,src:&Path,password:Zeroizing<String>,mode:RestoreMode)->Result<(),String> {
    let temp=TempDir::new(&std::env::temp_dir())?;let unpacked=unpack(src,&password,&temp.0)?;
    let _files=storage.file_gate.lock().map_err(error)?;
    let root=storage.data_dir();let staged=Connection::open(unpacked.join("litepaste.db")).map_err(error)?;remap_paths(&staged,&root)?;drop(staged);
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
            note=CASE WHEN excluded.note!='' THEN excluded.note ELSE clips.note END,rich_flags=clips.rich_flags|excluded.rich_flags,is_sensitive=MAX(clips.is_sensitive,excluded.is_sensitive),
            group_id=CASE WHEN clips.group_id=0 THEN excluded.group_id ELSE clips.group_id END,deleted_at=MIN(clips.deleted_at,excluded.deleted_at),updated_at=MAX(clips.updated_at,excluded.updated_at);
            INSERT INTO clip_payloads(clip_id,html_blob,rtf_blob) SELECT c.id,p.html_blob,p.rtf_blob FROM imported.clip_payloads p JOIN imported.clips old ON old.id=p.clip_id JOIN clips c ON c.hash=old.hash WHERE true
            ON CONFLICT(clip_id) DO UPDATE SET html_blob=CASE WHEN length(excluded.html_blob)>0 THEN excluded.html_blob ELSE html_blob END,rtf_blob=CASE WHEN length(excluded.rtf_blob)>0 THEN excluded.rtf_blob ELSE rtf_blob END;").map_err(error)?;
        for dir in ["images","app_icons"] {copy_tree(&unpacked.join(dir),&storage.data_dir().join(dir))?;}
        tx.commit().map_err(error)
    })();
    let detached=conn.execute_batch("DETACH DATABASE imported").map_err(error);result.and(detached)
}
fn overwrite(storage:&Storage,unpacked:&Path)->Result<(),String> {
    let root=storage.data_dir();let parent=root.parent().ok_or("数据目录无父目录")?;let stage=TempDir::new(parent)?;
    fs::copy(unpacked.join("litepaste.db"),stage.0.join("litepaste.db")).map_err(error)?;
    for dir in ["images","app_icons"]{copy_tree(&unpacked.join(dir),&stage.0.join(dir))?;}
    let previous=root.with_file_name(format!("{}.bak_prev",root.file_name().ok_or("数据目录无效")?.to_string_lossy()));
    if previous.exists(){return Err("已有 .bak_prev 回滚目录，请先检查它".into());}
    let mut conn=storage.conn.lock().map_err(error)?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").map_err(error)?;
    let empty=Connection::open_in_memory().map_err(error)?;drop(std::mem::replace(&mut *conn,empty));
    let result:Result<(),String>=(|| {fs::rename(&root,&previous).map_err(error)?;fs::rename(&stage.0,&root).map_err(error)?;
        let opened=Storage::open_at(root.clone())?;let next=std::mem::replace(&mut *opened.conn.lock().map_err(error)?,Connection::open_in_memory().map_err(error)?);
        *conn=next;storage.generation.fetch_add(1,Ordering::AcqRel);Ok(())})();
    if result.is_err(){if previous.exists(){if root.exists(){let _=fs::remove_dir_all(&root);}fs::rename(&previous,&root).map_err(error)?;}*conn=Connection::open(root.join("litepaste.db")).map_err(error)?;crate::storage::initialize_search(&conn).map_err(error)?;}
    result?;fs::remove_dir_all(previous).map_err(error)?;Ok(())
}
pub fn relocate_data_dir(storage:&Storage,target:&Path)->Result<(),String> {relocate_at(storage,target,&Storage::bootstrap_dir()?)}
fn relocate_at(storage:&Storage,target:&Path,bootstrap:&Path)->Result<(),String> {
    let _files=storage.file_gate.lock().map_err(error)?;let root=storage.data_dir();
    if target==root {return Ok(());}
    if target.exists()&&fs::read_dir(target).map_err(error)?.next().is_some(){return Err("请选择空目录，避免覆盖已有文件".into());}
    fs::create_dir_all(target).map_err(error)?;let target=target.canonicalize().map_err(error)?;
    let mut conn=storage.conn.lock().map_err(error)?;conn.execute("VACUUM INTO ?1",[target.join("litepaste.db").to_string_lossy().as_ref()]).map_err(error)?;
    for dir in ["images","app_icons"]{copy_tree(&root.join(dir),&target.join(dir))?;}
    let opened=Storage::open_at(target.clone())?;
    {let next=opened.conn.lock().map_err(error)?;
        for column in ["image_path","thumb_path","source_exe"] {let mut stmt=next.prepare(&format!("SELECT id,{column} FROM clips")).map_err(error)?;let mut rows=stmt.query([]).map_err(error)?;while let Some(row)=rows.next().map_err(error)?{let id:i64=row.get(0).map_err(error)?;let p:String=row.get(1).map_err(error)?;if let Ok(relative)=Path::new(&p).strip_prefix(&root){next.execute(&format!("UPDATE clips SET {column}=?1 WHERE id=?2"),params![target.join(relative).to_string_lossy(),id]).map_err(error)?;}}}
        next.execute("UPDATE clips SET content=image_path WHERE kind='image'",[]).map_err(error)?;
    }
    fs::create_dir_all(bootstrap).map_err(error)?;let pointer=TempDir::new(bootstrap)?;fs::write(pointer.0.join("data_root.txt"),target.to_string_lossy().as_bytes()).map_err(error)?;replace_file(&pointer.0.join("data_root.txt"),&bootstrap.join("data_root.txt"))?;
    *conn=std::mem::replace(&mut *opened.conn.lock().map_err(error)?,Connection::open_in_memory().map_err(error)?);
    *storage.root.write().map_err(error)?=target;storage.generation.fetch_add(1,Ordering::AcqRel);Ok(())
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
            relocate_at(&target,&new_root,&bootstrap).unwrap();assert_eq!(Storage::resolve_data_root(&bootstrap),new_root.canonicalize().unwrap());assert_eq!(clone.data_dir(),target.data_dir());
            clone.upsert_text("after relocation","test").unwrap();let reopened=Storage::open_at(Storage::resolve_data_root(&bootstrap)).unwrap();assert_eq!(reopened.total_count(),3);
            assert!(reopened.query("all","image","",80).unwrap().0.iter().all(|r|Path::new(&r.image_path).is_file()));
        }
    }
    #[test]
    fn restore_remaps_packed_image_before_cleaning_file_history() {
        let source=crate::storage::tests::fixture();let dir=TempDir::new(source.data_dir().parent().unwrap()).unwrap();
        let (_,original,_)=source.upsert_image(&[9,70,120,255],None,1,1,"Editor").unwrap();let expected=fs::read(&original).unwrap();
        let ordinary=dir.0.join("design.png");fs::write(&ordinary,&expected).unwrap();let id=source.upsert_files(&[ordinary.to_string_lossy().into_owned()],"Explorer").unwrap();
        source.conn.lock().unwrap().execute("UPDATE clips SET preview=content WHERE id=?1",[id]).unwrap();source.upsert_files(&[dir.0.join("ClipboardTmp/gone.png").to_string_lossy().into_owned()],"Relay").unwrap();
        source.conn.lock().unwrap().execute_batch("UPDATE clips SET hash_ver=0 WHERE kind='files'; UPDATE clips SET hash_ver=1 WHERE kind='image';").unwrap();
        let archive=dir.0.join("roundtrip.lpbackup");export(&source,&archive,password("" )).unwrap();fs::remove_file(original).unwrap();
        for mode in [RestoreMode::Merge,RestoreMode::Overwrite] {let target=crate::storage::tests::fixture();restore(&target,&archive,password(""),mode).unwrap();
            let rows=target.query("all","","",10).unwrap().0;assert_eq!(rows.len(),2);let file=rows.iter().find(|row|row.kind=="files").unwrap();assert_eq!(file.preview,"design.png");assert_eq!(Path::new(&file.content),ordinary);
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
}
