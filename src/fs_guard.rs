//! 不依赖存储和备份业务的本地文件安全原语。
use std::fs::{self,File};
use std::path::{Path,PathBuf};
use sha2::{Digest,Sha256};

fn error(e:impl std::fmt::Display)->String {e.to_string()}
pub(crate) fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let mut b = [0u8; N];
    unsafe { BCryptGenRandom(BCRYPT_ALG_HANDLE::default(), &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(error)?;
    Ok(b)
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
    if target.parent() != Some(dir) {
        return Err("目标安全文件不在受保护安全目录内".into());
    }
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
    for _attempt in 0..32u64 {
        let nonce = u64::from_le_bytes(random_bytes::<8>()?);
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
    replace_file(&tmp, target).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

pub(crate) fn replace_file(src:&Path,dest:&Path)->Result<(),String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MoveFileExW,MOVEFILE_REPLACE_EXISTING,MOVEFILE_WRITE_THROUGH};
    let a:Vec<u16>=src.as_os_str().encode_wide().chain(Some(0)).collect();let b:Vec<u16>=dest.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {MoveFileExW(windows::core::PCWSTR(a.as_ptr()),windows::core::PCWSTR(b.as_ptr()),MOVEFILE_REPLACE_EXISTING|MOVEFILE_WRITE_THROUGH)}.map_err(error)
}
pub(crate) fn move_file_no_overwrite(src:&Path,dest:&Path)->Result<(),String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MoveFileExW,MOVEFILE_WRITE_THROUGH};
    let a:Vec<u16>=src.as_os_str().encode_wide().chain(Some(0)).collect();let b:Vec<u16>=dest.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {MoveFileExW(windows::core::PCWSTR(a.as_ptr()),windows::core::PCWSTR(b.as_ptr()),MOVEFILE_WRITE_THROUGH)}.map_err(error)
}
pub(crate) fn is_unc_like(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let raw = path.to_string_lossy().replace('/', "\\");
    // 先归一化斜杠再判断前缀，避免 "//?/D:/..." 被 Rust 解析成 Prefix::UNC("?", "D:")。
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        return !(bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\');
    }
    if let Some(Component::Prefix(prefix)) = Path::new(&raw).components().next() {
        return !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_));
    }
    raw.starts_with(r"\\") || raw.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("unc\\"))
}

pub(crate) fn clean_local_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if !raw.to_ascii_lowercase().starts_with(r"\\?\unc\") {
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            if stripped.len() < 240 {
                return PathBuf::from(stripped);
            }
        }
    }
    path.to_path_buf()
}

pub(crate) fn canonicalize_with_missing_tail(path: &Path) -> PathBuf {
    if let Ok(canon) = path.canonicalize() {
        return canon;
    }
    use std::path::Component;
    let mut tail = Vec::new();
    let mut cur = path;
    while let (Some(parent), Some(name)) = (cur.parent(), cur.file_name()) {
        if matches!(Path::new(name).components().next(), Some(Component::Normal(_))) {
            tail.push(name.to_os_string());
            if let Ok(mut base_canon) = parent.canonicalize() {
                for seg in tail.into_iter().rev() {
                    base_canon.push(seg);
                }
                return base_canon;
            }
            cur = parent;
        } else {
            break;
        }
    }
    path.to_path_buf()
}

pub(crate) fn normalize_local_key(path: &Path) -> String {
    let resolved = canonicalize_with_missing_tail(path);
    let mut s = resolved.to_string_lossy().replace('/', "\\").to_lowercase();
    if let Some(unc) = s.strip_prefix(r"\\?\unc\") {
        s = format!(r"\\{unc}");
    } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
        s = stripped.to_string();
    }
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    if s.len() == 2 && s.ends_with(':') {
        s.push('\\');
    }
    s
}

pub(crate) fn same_local_path(a: &Path, b: &Path) -> bool {
    normalize_local_key(a) == normalize_local_key(b)
}

pub(crate) fn is_drive_root(path: &Path) -> bool {
    let raw = path.to_string_lossy().replace('/', "\\");
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let trimmed = stripped.trim_end_matches('\\');
    trimmed.len() <= 2 && trimmed.ends_with(':')
}

pub(crate) const ATTR_REPARSE_POINT: u32 = 0x0400;

pub(crate) fn is_reparse_or_symlink(path: &Path) -> Result<bool, String> {
    use std::os::windows::fs::MetadataExt;
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_symlink()
            || (meta.file_attributes() & ATTR_REPARSE_POINT) != 0),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(error(e)),
    }
}

pub(crate) fn is_regular_non_reparse_file(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.is_file()
            && !meta.file_type().is_symlink()
            && (meta.file_attributes() & ATTR_REPARSE_POINT) == 0
    })
}

pub(crate) fn ensure_dir_not_reparse(path: &Path, label: &str) -> Result<(), String> {
    if is_reparse_or_symlink(path)? {
        return Err(format!("{label}包含符号链接或 NTFS 目录联接，已拒绝操作"));
    }
    Ok(())
}

fn open_non_reparse_readonly_inner(path: &Path) -> Result<(File, u64), Option<String>> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ, OPEN_EXISTING,
    };

    let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            (FILE_READ_DATA | FILE_READ_ATTRIBUTES).0,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            HANDLE::default(),
        )
    }
    .map_err(|e| {
        let code = e.code();
        if code == ERROR_FILE_NOT_FOUND.to_hresult() || code == ERROR_PATH_NOT_FOUND.to_hresult() {
            None
        } else {
            Some(error(e))
        }
    })?;
    let file = unsafe { File::from_raw_handle(handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(handle, &mut info) }.is_err() {
        return Err(Some("读取文件句柄属性失败".into()));
    }
    if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT).0 != 0 {
        return Err(Some("受管资源不是普通文件或包含重解析点".into()));
    }
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    Ok((file, size))
}

/// 以 `FILE_FLAG_OPEN_REPARSE_POINT` 原子只读打开普通非重解析文件，消除 metadata+open TOCTOU。
pub(crate) fn open_regular_non_reparse_readonly(path: &Path) -> Result<File, String> {
    open_non_reparse_readonly_inner(path)
        .map(|(file, _)| file)
        .map_err(|e| e.unwrap_or_else(|| "文件不存在".into()))
}

/// 以句柄级非重解析校验 + 大小上限读取文件；文件不存在返回 `Ok(None)`。
pub(crate) fn read_regular_non_reparse_capped(
    path: &Path,
    max_bytes: u64,
    label: &str,
) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read;
    let (file, size) = match open_non_reparse_readonly_inner(path) {
        Ok(pair) => pair,
        Err(None) => return Ok(None),
        Err(Some(e)) => return Err(format!("读取{label}失败: {e}")),
    };
    if size > max_bytes {
        return Err(format!("{label}超出大小上限"));
    }
    let mut buf = Vec::with_capacity(size.min(64 * 1024) as usize);
    file.take(max_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("读取{label}失败: {e}"))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("{label}超出大小上限"));
    }
    Ok(Some(buf))
}

pub(crate) fn sha256_file(path: &Path) -> Result<(u64, [u8; 32]), String> {
    let mut file = open_regular_non_reparse_readonly(path)?;
    sha256_handle(&mut file)
}

pub(crate) fn sha256_handle(file: &mut File) -> Result<(u64, [u8; 32]), String> {
    let mut hasher = Sha256::new();
    let len = std::io::copy(file, &mut hasher).map_err(error)?;
    Ok((len, hasher.finalize().into()))
}

pub(crate) fn is_hex_len(s: &str, expected: usize) -> bool {
    expected > 0 && s.len() == expected && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn is_managed_image_filename(name: &str) -> bool {
    if !name.is_ascii() {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if lower.len() == 77
        && lower.starts_with("th_")
        && lower.ends_with("_thumb.png")
        && is_hex_len(&lower[3..67], 64)
    {
        return true;
    }
    if lower.len() == 74 && lower.ends_with("_thumb.png") && is_hex_len(&lower[..64], 64) {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("clip_") {
        if let Some(core) = rest
            .strip_suffix("_thumb.png")
            .or_else(|| rest.strip_suffix(".png"))
        {
            if (12..=64).contains(&core.len()) && is_hex_len(core, core.len()) {
                return true;
            }
        }
    }
    if let Some((stem, ext)) = lower.split_once('.') {
        if !ext.contains('.')
            && is_hex_len(stem, 64)
            && matches!(
                ext,
                "png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif" | "apng" | "bin"
            )
        {
            return true;
        }
    }
    false
}

pub(crate) fn is_managed_app_icon_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.len() == 32
        && lower.starts_with("app_")
        && lower.ends_with(".png")
        && is_hex_len(&lower[4..28], 24)
    {
        return true;
    }
    if let Some((stem, ext)) = lower.split_once('.') {
        if !ext.contains('.') && is_hex_len(stem, 64) && matches!(ext, "png" | "ico" | "bin") {
            return true;
        }
    }
    false
}

pub(crate) fn is_strict_managed_child_file(
    file_path: &Path,
    expected_parent_dir: &Path,
    is_images: bool,
) -> bool {
    use std::path::Component;
    if is_unc_like(file_path) || is_unc_like(expected_parent_dir) {
        return false;
    }
    if file_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let Some(fname) = file_path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let valid_name = if is_images {
        is_managed_image_filename(fname)
    } else {
        is_managed_app_icon_filename(fname)
    };
    if !valid_name
        || !expected_parent_dir.is_dir()
        || is_reparse_or_symlink(expected_parent_dir).unwrap_or(true)
        || !is_regular_non_reparse_file(file_path)
    {
        return false;
    }
    let (Ok(file_canon), Ok(parent_canon)) =
        (file_path.canonicalize(), expected_parent_dir.canonicalize())
    else {
        return false;
    };
    file_canon.parent() == Some(parent_canon.as_path())
}

pub(crate) enum RemoveFileOutcome {
    Deleted,
    NotFound,
    TransientBusy,
    ForeignMismatch,
}

impl RemoveFileOutcome {
    pub(crate) fn removed_or_absent(self) -> bool {
        matches!(self, Self::Deleted | Self::NotFound)
    }
}

// 只读校验时禁止写入和更名，删除时独占打开。所有校验都针对返回的句柄。
pub(crate) fn open_verified_file(
    path: &Path,
    expected_len: u64,
    expected_hash: &[u8; 32],
    delete: bool,
) -> Result<File, RemoveFileOutcome> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_LOCK_VIOLATION, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION,
        HANDLE,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle,
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
        FILE_SHARE_NONE, FILE_SHARE_READ, OPEN_EXISTING,
    };
    use RemoveFileOutcome::*;

    let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let read = FILE_READ_DATA | FILE_READ_ATTRIBUTES;
    let (access, share, mut retries) = if delete {
        (read | DELETE, FILE_SHARE_NONE, 3)
    } else {
        (read, FILE_SHARE_READ, 0)
    };
    let handle = loop {
        let result = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                access.0,
                share,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                HANDLE::default(),
            )
        };
        match result {
            Ok(handle) => break handle,
            Err(e) => {
                let code = e.code();
                if code == ERROR_FILE_NOT_FOUND.to_hresult() || code == ERROR_PATH_NOT_FOUND.to_hresult() {
                    return Err(NotFound);
                }
                if retries == 0 || (code != ERROR_SHARING_VIOLATION.to_hresult()
                    && code != ERROR_LOCK_VIOLATION.to_hresult())
                {
                    return Err(TransientBusy);
                }
                retries -= 1;
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }
    };
    // CreateFileW 成功后由 File 独占句柄，所有提前返回路径均会关闭它。
    let mut file = unsafe { File::from_raw_handle(handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(handle, &mut info) }.is_err() {
        return Err(TransientBusy);
    }
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT).0 != 0
        || size != expected_len
    {
        return Err(ForeignMismatch);
    }
    match sha256_handle(&mut file) {
        Ok((len, hash)) if len == expected_len && &hash == expected_hash => {}
        Ok(_) => return Err(ForeignMismatch),
        Err(_) => return Err(TransientBusy),
    }
    Ok(file)
}

pub(crate) fn open_verified_readonly_pin(path: &Path, expected_len: u64, expected_hash: &[u8; 32]) -> Option<File> {
    open_verified_file(path, expected_len, expected_hash, false).ok()
}

pub(crate) fn set_delete_disposition(file: &File, delete: bool) -> windows::core::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
    };

    let handle = HANDLE(file.as_raw_handle());
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: delete.into() };
    unsafe {
        SetFileInformationByHandle(
            handle,
            FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
}

pub(crate) fn remove_verified_file_atomic(path: &Path, expected_len: u64, expected_hash: &[u8; 32]) -> RemoveFileOutcome {
    let file = match open_verified_file(path, expected_len, expected_hash, true) {
        Ok(file) => file,
        Err(outcome) => return outcome,
    };
    let result = set_delete_disposition(&file, true);
    drop(file);
    if result.is_ok() {
        RemoveFileOutcome::Deleted
    } else {
        RemoveFileOutcome::TransientBusy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capped_non_reparse_read_and_temp_parent_guard() {
        let dir = std::env::temp_dir().join(format!(
            "litepaste-fs-guard-{}-{}",
            std::process::id(),
            u64::from_le_bytes(random_bytes::<8>().unwrap())
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.bin");
        assert_eq!(read_regular_non_reparse_capped(&file, 16, "样本").unwrap(), None);
        assert!(read_regular_non_reparse_capped(&dir, 16, "目录").is_err());
        fs::write(&file, b"0123456789abcdef").unwrap();
        assert_eq!(
            read_regular_non_reparse_capped(&file, 16, "样本").unwrap().as_deref(),
            Some(&b"0123456789abcdef"[..])
        );
        assert!(read_regular_non_reparse_capped(&file, 15, "样本").is_err());
        let other = dir.join("nested");
        fs::create_dir_all(&other).unwrap();
        assert!(write_exclusive_temp_and_replace(&dir, "sample", &other.join("x.bin"), b"ok").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_unc_like_allows_verbatim_disk_with_forward_slashes_only() {
        for local in [
            r"D:\data\Images\photo.png",
            r"\\?\D:\data\Images\photo.png",
            "//?/D:/data/Images/photo.png",
        ] {
            assert!(!is_unc_like(Path::new(local)), "{local}");
        }
        for unc in [
            r"\\server\share\a.png",
            "//server/share/a.png",
            r"\\?\UNC\server\share\a.png",
            "//?/UNC/server/share/a.png",
            "//?/unc/server/share/a.png",
            r"\\.\D:\a.png",
            "//./D:/a.png",
            "//?/D:relative.png",
            "//?/Volume{1234}/a.png",
            r"unc\server\share\a.png",
        ] {
            assert!(is_unc_like(Path::new(unc)), "{unc}");
        }
    }
}

