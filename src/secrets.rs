use std::fs;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const OCR_KEY_FILE: &str = "ocr_api_key.dpapi";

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
    fs::create_dir_all(config_dir).map_err(|e| format!("创建配置目录失败: {e}"))?;
    let mut payload = Zeroizing::new(Vec::new());
    serde_json::to_writer(&mut *payload, &std::collections::BTreeMap::from([("origin", origin), ("key", trimmed)]))
        .map_err(|_| "序列化凭据失败")?;
    let encrypted = dpapi_protect(&payload)?;
    let tmp = config_dir.join(format!(".{OCR_KEY_FILE}.{}.tmp", std::process::id()));
    {
        use std::io::Write;
        let mut f = fs::File::create(&tmp).map_err(|e| format!("创建加密凭据临时文件失败: {e}"))?;
        f.write_all(&encrypted).map_err(|e| format!("写入加密凭据失败: {e}"))?;
        f.sync_all().map_err(|e| format!("落盘加密凭据失败: {e}"))?;
    }
    atomic_replace_file(&tmp, &path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("原子保存 OCR API Key 失败: {e}")
    })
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
