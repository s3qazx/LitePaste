use windows::core::{w,PCWSTR};
use windows::Win32::Networking::WinHttp::*;
struct Internet(*mut std::ffi::c_void);
impl Internet { fn new(h:*mut std::ffi::c_void) -> Result<Self,String> { if h.is_null() {Err(windows::core::Error::from_win32().to_string())} else {Ok(Self(h))} } }
impl Drop for Internet { fn drop(&mut self) { unsafe {let _=WinHttpCloseHandle(self.0);} } }
fn version(raw:&str) -> Option<[u64;3]> {
    let raw=raw.strip_prefix('v').unwrap_or(raw);let mut parts=raw.split('.');
    let v=[parts.next()?.parse().ok()?,parts.next()?.parse().ok()?,parts.next()?.parse().ok()?];
    parts.next().is_none().then_some(v)
}
pub fn parse_release(bytes:&[u8],current:&str) -> Result<Option<(String,String)>,String> {
    let json:serde_json::Value=serde_json::from_slice(bytes).map_err(|e|e.to_string())?;
    let tag=json["tag_name"].as_str().ok_or("更新响应缺少版本号")?;
    let url=json["html_url"].as_str().ok_or("更新响应缺少下载页")?;
    if url != format!("https://github.com/s3qazx/LitePaste/releases/tag/{tag}") || tag.chars().any(|c| !c.is_ascii_digit() && c != 'v' && c != '.') { return Err("更新地址不属于本仓库".into()); }
    let latest=version(tag).ok_or("无法识别版本号")?;let current=version(current).ok_or("无法识别当前版本号")?;
    Ok((latest>current).then(||(tag.into(),url.into())))
}
pub fn check_latest() -> Result<Option<(String,String)>,String> {
    unsafe {
        let agent:Vec<u16>=format!("LitePaste/{}",env!("CARGO_PKG_VERSION")).encode_utf16().chain(Some(0)).collect();
        let session=Internet::new(WinHttpOpen(PCWSTR(agent.as_ptr()),WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,None,None,0))?;
        WinHttpSetTimeouts(session.0,5000,5000,5000,5000).map_err(|e|e.to_string())?;
        let conn=Internet::new(WinHttpConnect(session.0,w!("api.github.com"),443,0))?;
        let request=Internet::new(WinHttpOpenRequest(conn.0,w!("GET"),w!("/repos/s3qazx/LitePaste/releases/latest"),None,None,std::ptr::null(),WINHTTP_FLAG_SECURE))?;
        // 禁止重定向，避免网络请求离开固定的 GitHub API。
        WinHttpSetOption(Some(request.0),WINHTTP_OPTION_DISABLE_FEATURE,Some(&WINHTTP_DISABLE_REDIRECTS.to_le_bytes())).map_err(|e|e.to_string())?;
        WinHttpSendRequest(request.0,None,None,0,0,0).map_err(|e|e.to_string())?;
        WinHttpReceiveResponse(request.0,std::ptr::null_mut()).map_err(|e|e.to_string())?;
        let mut status=0u32;let mut len=4;
        WinHttpQueryHeaders(request.0,WINHTTP_QUERY_STATUS_CODE|WINHTTP_QUERY_FLAG_NUMBER,None,Some((&mut status as *mut u32).cast()),&mut len,std::ptr::null_mut()).map_err(|e|e.to_string())?;
        if status!=200 {return Err(format!("检查更新失败：HTTP {status}"));}
        let mut body=Vec::new();let mut chunk=[0u8;8192];
        loop {let mut n=0;WinHttpReadData(request.0,chunk.as_mut_ptr().cast(),chunk.len() as u32,&mut n).map_err(|e|e.to_string())?;if n==0 {break;}
    if body.len()+n as usize>128*1024 {return Err("更新响应超过 128 KiB".into());}body.extend_from_slice(&chunk[..n as usize]);}
        parse_release(&body,env!("CARGO_PKG_VERSION"))
    }
}
#[cfg(test)] mod tests {
    use super::*;
    #[test] fn versions_and_url_allowlist() {
        assert!(version("v0.5.0")<version("0.5.1"));assert!(version("0.5.1")<version("1.0.0"));assert!(version("0.5.0.beta").is_none());
        let response=|url|serde_json::json!({"tag_name":"v0.5.1","html_url":url}).to_string();
        assert!(parse_release(response("https://github.com/s3qazx/LitePaste/releases/tag/v0.5.1").as_bytes(),"0.5.0").unwrap().is_some());
        for url in ["https://evil.test/releases/tag/v0.5.1","https://github.com/s3qazx/LitePaste.evil/releases/","https://github.com/s3qazx/LitePaste/../evil/","https://github.com/s3qazx/LitePaste/releases/../../evil"] { assert!(parse_release(response(url).as_bytes(),"0.5.0").is_err()); }
    }
}
