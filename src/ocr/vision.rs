use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::*;
use zeroize::Zeroizing;

use crate::ocr::ppocr::decode_bounded_path;

pub const DEFAULT_VISION_PROMPT: &str = "请准确提取图片中的全部文字，严格保留原有换行、代码缩进与表格排版，不要输出任何额外说明或前后缀。";
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_IMAGE_EDGE: u32 = 2048;

#[derive(Debug, Clone)]
pub struct VisionConfig {
    pub endpoint: String,
    pub model: String,
    pub prompt: String,
    pub api_key: Zeroizing<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedEndpoint {
    pub is_https: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

struct Internet(*mut std::ffi::c_void);
impl Internet {
    fn new(h: *mut std::ffi::c_void) -> Result<Self, String> {
        if h.is_null() {
            Err(windows::core::Error::from_win32().to_string())
        } else {
            Ok(Self(h))
        }
    }
}
impl Drop for Internet {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// 校验并规范化 OpenAI 兼容端点：仅允许本机回环使用 http://，公网强制 https://；拒绝控制字符、空白与片段
pub(crate) fn parse_and_validate_endpoint(raw: &str) -> Result<ParsedEndpoint, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请先配置 Vision 接口地址".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("Vision 接口地址包含非法空白或控制字符".into());
    }
    if trimmed.contains('#') {
        return Err("Vision 接口地址不允许包含 # 片段".into());
    }
    let (is_https, rest) = if trimmed.as_bytes().get(..8).is_some_and(|p| p.eq_ignore_ascii_case(b"https://")) {
        (true, &trimmed[8..])
    } else if trimmed.as_bytes().get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"http://")) {
        (false, &trimmed[7..])
    } else {
        return Err("Vision 接口地址必须以 https:// 或 http://（仅限本机）开头".into());
    };
    if rest.is_empty() {
        return Err("Vision 接口地址缺少主机名".into());
    }
    let (authority, raw_path) = match rest.find(['/', '?']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.contains('@') {
        return Err("Vision 接口地址不支持内嵌用户信息".into());
    }

    let (host, port) = if let Some(bracket_end) = authority.strip_prefix('[').and_then(|s| s.find(']')) {
        let host_part = &authority[1..1 + bracket_end];
        let after = &authority[2 + bracket_end..];
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>().map_err(|_| "Vision 接口端口无效")?
        } else if after.is_empty() {
            if is_https { 443 } else { 80 }
        } else {
            return Err("Vision 接口 IPv6 主机格式无效".into());
        };
        (host_part.parse::<std::net::Ipv6Addr>().map_err(|_| "IPv6 地址无效")?.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return Err("IPv6 地址必须使用方括号包裹（如 http://[::1]:11434/v1）".into());
        }
        let port = p.parse::<u16>().map_err(|_| "Vision 接口端口无效")?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), if is_https { 443 } else { 80 })
    };

    if host.is_empty() || host.contains(['\\', '[', ']', '%']) || port == 0 {
        return Err("Vision 接口主机名或端口无效".into());
    }
    if !is_https && !is_loopback_host(&host) {
        return Err("安全限制：非本机地址必须使用 https:// 传输，避免泄露截图与 API Key".into());
    }

    let path = normalize_completions_path(raw_path);
    Ok(ParsedEndpoint {
        is_https,
        host,
        port,
        path,
    })
}

pub fn endpoint_origin(raw_url: &str) -> Result<String, String> {
    let endpoint = parse_and_validate_endpoint(raw_url)?;
    let scheme = if endpoint.is_https { "https" } else { "http" };
    let host = if endpoint.host.contains(':') {
        format!("[{}]", endpoint.host)
    } else {
        endpoint.host.to_ascii_lowercase()
    };
    Ok(format!("{scheme}://{host}:{}", endpoint.port))
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

fn normalize_completions_path(raw_path: &str) -> String {
    if raw_path.is_empty() || raw_path == "/" {
        return "/v1/chat/completions".into();
    }
    if raw_path.contains('?') {
        return raw_path.to_string();
    }
    let clean = raw_path.trim_end_matches('/');
    if clean.ends_with("/chat/completions") {
        clean.to_string()
    } else if clean.ends_with("/v1") {
        format!("{clean}/chat/completions")
    } else {
        raw_path.to_string()
    }
}

/// 调用 OpenAI 兼容 `/v1/chat/completions` 接口识别本地图片文件
pub fn recognize_image_file(path: &Path, cfg: &VisionConfig) -> Result<String, String> {
    recognize_image_file_cancelable(path, cfg, None)
}

pub(crate) fn recognize_image_file_cancelable(
    path: &Path,
    cfg: &VisionConfig,
    cancel: Option<&AtomicBool>,
) -> Result<String, String> {
    check_canceled(cancel)?;
    let image = decode_bounded_path(path)?;
    check_canceled(cancel)?;
    let png = encode_bounded_png(image)?;
    recognize_png_bytes_cancelable(&png, cfg, cancel)
}

/// 调用 OpenAI 兼容 `/v1/chat/completions` 接口识别内存 PNG 字节
pub fn recognize_png_bytes(png: &[u8], cfg: &VisionConfig) -> Result<String, String> {
    recognize_png_bytes_cancelable(png, cfg, None)
}

pub(crate) fn recognize_png_bytes_cancelable(
    png: &[u8],
    cfg: &VisionConfig,
    cancel: Option<&AtomicBool>,
) -> Result<String, String> {
    check_canceled(cancel)?;
    let endpoint = parse_and_validate_endpoint(&cfg.endpoint)?;
    let model = cfg.model.trim();
    if model.is_empty() {
        return Err("请先填写 Vision 模型名称（例如 glm-ocr / qwen2.5vl:7b / gpt-4o-mini）".into());
    }
    let prompt = if cfg.prompt.trim().is_empty() {
        DEFAULT_VISION_PROMPT
    } else {
        cfg.prompt.trim()
    };

    let b64 = base64_encode(png);
    let data_uri = format!("data:image/png;base64,{b64}");
    let payload = serde_json::json!({
        "model": model,
        "temperature": 0.0,
        "messages": [
            {
                "role": "user",
                "content": [
                    { "type": "text", "text": prompt },
                    { "type": "image_url", "image_url": { "url": data_uri } }
                ]
            }
        ]
    });
    let body = serde_json::to_vec(&payload).map_err(|e| format!("构造 Vision 请求失败: {e}"))?;
    let (status, resp_bytes) = post_json_winhttp(&endpoint, cfg.api_key.as_str(), &body, cancel)?;
    parse_vision_response(status, &resp_bytes)
}

fn check_canceled(cancel: Option<&AtomicBool>) -> Result<(), String> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        Err("Vision OCR 请求已取消".into())
    } else {
        Ok(())
    }
}

fn encode_bounded_png(src: image::DynamicImage) -> Result<Vec<u8>, String> {
    let resized = if src.width() > MAX_IMAGE_EDGE || src.height() > MAX_IMAGE_EDGE {
        src.resize(
            MAX_IMAGE_EDGE,
            MAX_IMAGE_EDGE,
            image::imageops::FilterType::Triangle,
        )
    } else {
        src
    };
    let mut buf = std::io::Cursor::new(Vec::new());
    resized
        .write_to(&mut buf, image::ImageFormat::Png)
        .map_err(|e| format!("编码 Vision PNG 失败: {e}"))?;
    Ok(buf.into_inner())
}

fn post_json_winhttp(
    endpoint: &ParsedEndpoint,
    api_key: &str,
    body: &[u8],
    cancel: Option<&AtomicBool>,
) -> Result<(u32, Vec<u8>), String> {
    check_canceled(cancel)?;
    let trimmed_key = api_key.trim();
    if trimmed_key.chars().any(|c| c.is_control()) {
        return Err("API Key 包含非法控制字符，已阻止发送请求".into());
    }
    unsafe {
        let agent: Vec<u16> = format!("LitePaste/{}", env!("CARGO_PKG_VERSION"))
            .encode_utf16()
            .chain(Some(0))
            .collect();
        // 本机回环端点直连，避免开启系统全局代理时劫持本地 Ollama / LM Studio 请求
        let access_type = if is_loopback_host(&endpoint.host) {
            WINHTTP_ACCESS_TYPE_NO_PROXY
        } else {
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
        };
        let session = Internet::new(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            access_type,
            None,
            None,
            0,
        ))?;
        // Resolve 5s, Connect 5s, Send 15s, Receive 30s（兼顾本地 VLM 推理与有界取消响应）
        WinHttpSetTimeouts(session.0, 5_000, 5_000, 15_000, 30_000)
            .map_err(|e| format!("设置超时失败: {e}"))?;

        let host_w: Vec<u16> = endpoint.host.encode_utf16().chain(Some(0)).collect();
        let conn = Internet::new(WinHttpConnect(
            session.0,
            PCWSTR(host_w.as_ptr()),
            endpoint.port,
            0,
        ))?;

        let verb_w: Vec<u16> = "POST".encode_utf16().chain(Some(0)).collect();
        let path_w: Vec<u16> = endpoint.path.encode_utf16().chain(Some(0)).collect();
        let flags = if endpoint.is_https {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let request = Internet::new(WinHttpOpenRequest(
            conn.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            None,
            None,
            std::ptr::null(),
            flags,
        ))?;

        // 禁用重定向，避免 Authorization 头被 301/302 带往第三方域名
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&WINHTTP_DISABLE_REDIRECTS.to_le_bytes()),
        )
        .map_err(|e| format!("禁用重定向失败: {e}"))?;

        let mut headers = Zeroizing::new(String::from(
            "Content-Type: application/json\r\nAccept: application/json\r\n",
        ));
        if !trimmed_key.is_empty() {
            headers.push_str("Authorization: Bearer ");
            headers.push_str(trimmed_key);
            headers.push_str("\r\n");
        }
        let headers_w = Zeroizing::new(headers.encode_utf16().collect::<Vec<u16>>());
        let body_len = u32::try_from(body.len()).map_err(|_| "图片编码体积超出 HTTP 限制")?;
        check_canceled(cancel)?;

        WinHttpSendRequest(
            request.0,
            Some(&headers_w),
            Some(body.as_ptr().cast()),
            body_len,
            body_len,
            0,
        )
        .map_err(|e| format!("发送 Vision 请求失败: {e}"))?;
        check_canceled(cancel)?;

        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("接收 Vision 响应失败: {e}"))?;

        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some((&mut status as *mut u32).cast()),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("读取 HTTP 状态码失败: {e}"))?;

        let mut out = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            check_canceled(cancel)?;
            let mut n = 0u32;
            WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut n,
            )
            .map_err(|e| format!("读取响应数据失败: {e}"))?;
            if n == 0 {
                break;
            }
            if out.len() + n as usize > MAX_RESPONSE_BYTES {
                return Err("Vision 响应超过 2 MiB 上限".into());
            }
            out.extend_from_slice(&chunk[..n as usize]);
        }
        Ok((status, out))
    }
}

pub(crate) fn parse_vision_response(status: u32, bytes: &[u8]) -> Result<String, String> {
    let json: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| {
        if status != 200 {
            format!("Vision 接口返回 HTTP {status}")
        } else {
            "Vision 接口返回的不是有效 JSON".to_string()
        }
    })?;

    if status != 200 {
        let msg = json["error"]["message"]
            .as_str()
            .or_else(|| json["error"].as_str())
            .or_else(|| json["message"].as_str())
            .unwrap_or("接口调用失败");
        let lower = msg.to_ascii_lowercase();
        let short: String = if lower.contains("sk-") || lower.contains("bearer") || crate::secrets::contains_secret(msg) {
            "接口错误详情已隐藏".into()
        } else {
            msg.chars().filter(|c| !c.is_control()).take(120).collect()
        };
        return Err(format!("Vision 接口错误 (HTTP {status}): {short}"));
    }

    let content = &json["choices"][0]["message"]["content"];
    let raw_text = if let Some(s) = content.as_str() {
        s.to_string()
    } else if let Some(arr) = content.as_array() {
        arr.iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        return Err("Vision 响应缺少 choices[0].message.content".into());
    };

    Ok(strip_think_blocks(&raw_text).trim().to_string())
}

fn strip_think_blocks(input: &str) -> String {
    let mut text = input.to_string();
    while let Some(start) = text.find("<think>") {
        if let Some(end_rel) = text[start..].find("</think>") {
            let end = start + end_rel + "</think>".len();
            text.replace_range(start..end, "");
        } else {
            // 响应被截断导致 <think> 未闭合时，丢弃尾部推理内容防止泄露
            text.truncate(start);
            break;
        }
    }
    text
}

pub(crate) fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn endpoint_validation_enforces_https_for_remote() {
        let local = parse_and_validate_endpoint("http://127.0.0.1:11434/v1").unwrap();
        assert!(!local.is_https);
        assert_eq!(local.host, "127.0.0.1");
        assert_eq!(local.port, 11434);
        assert_eq!(local.path, "/v1/chat/completions");

        let v6 = parse_and_validate_endpoint("http://[::1]:1234/v1/chat/completions").unwrap();
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, 1234);

        let remote = parse_and_validate_endpoint("https://api.example.com/v1").unwrap();
        assert!(remote.is_https);
        assert_eq!(remote.port, 443);
        assert_eq!(remote.path, "/v1/chat/completions");

        assert!(parse_and_validate_endpoint("http://api.example.com/v1/chat/completions").is_err());
        assert!(parse_and_validate_endpoint("ftp://127.0.0.1/v1").is_err());
        assert!(parse_and_validate_endpoint("HTTPS://api.example.com/v1").is_ok());
        assert!(parse_and_validate_endpoint("http://127.0.0.1:0/v1").is_err());
        assert!(parse_and_validate_endpoint("https://api.example.com/v1\r\nX-Inject: 1").is_err());
        assert!(parse_and_validate_endpoint("https://api.example.com/v1#frag").is_err());
        assert!(parse_and_validate_endpoint("http://::1:11434/v1").is_err());
    }

    #[test]
    fn base64_and_response_parsing() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"LitePaste"), "TGl0ZVBhc3Rl");

        let ok_body = br#"{"choices":[{"message":{"content":"<think>reasoning</think>\nHello OCR\nLine 2"}}]}"#;
        assert_eq!(parse_vision_response(200, ok_body).unwrap(), "Hello OCR\nLine 2");

        let array_body = br#"{"choices":[{"message":{"content":[{"type":"text","text":"Part A"},{"type":"text","text":"Part B"}]}}]}"#;
        assert_eq!(parse_vision_response(200, array_body).unwrap(), "Part A\nPart B");

        let err_body = br#"{"error":{"message":"Invalid API key"}}"#;
        let err = parse_vision_response(401, err_body).unwrap_err();
        assert!(err.contains("401") && err.contains("Invalid API key"));
    }

    #[test]
    fn mock_localhost_openai_vision_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if header_end.is_none() {
                    if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&req[..pos]);
                        for line in headers.lines() {
                            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if req.len() >= end + content_len {
                        break;
                    }
                }
            }
            let raw_req = String::from_utf8_lossy(&req).to_string();
            assert!(raw_req.contains("POST /v1/chat/completions"));
            assert!(raw_req.contains("Authorization: Bearer mock-key"));
            assert!(raw_req.contains("data:image/png;base64,"));
            let body = r#"{"choices":[{"message":{"content":"Mock Vision OK"}}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });

        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 255, 255, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let cfg = VisionConfig {
            endpoint: format!("http://127.0.0.1:{}/v1", addr.port()),
            model: "mock-vlm".into(),
            prompt: String::new(),
            api_key: Zeroizing::new("mock-key".into()),
        };
        let out = recognize_png_bytes(&png.into_inner(), &cfg).unwrap();
        assert_eq!(out, "Mock Vision OK");
        handle.join().unwrap();

        // CRLF 头注入防护
        let bad_cfg = VisionConfig {
            endpoint: "https://api.example.com/v1".into(),
            model: "mock-vlm".into(),
            prompt: String::new(),
            api_key: Zeroizing::new("sk-abc\r\nX-Evil: 1".into()),
        };
        assert!(recognize_png_bytes(&[0u8; 4], &bad_cfg).unwrap_err().contains("控制字符"));
    }

    #[test]
    fn origins_and_utf8_prefixes() {
        assert_eq!(endpoint_origin("HTTPS://API.OpenAI.com/v1?q=1").unwrap(), "https://api.openai.com:443");
        assert_eq!(endpoint_origin("http://[::1]:11434/v1").unwrap(), "http://[::1]:11434");
        for raw in ["https://[host]", "中文地址不是网址", "https:/字", "http:/字", "https://a\\b"] {
            assert!(endpoint_origin(raw).is_err());
        }
    }

    #[test]
    fn remote_errors_are_bounded_and_redacted() {
        for msg in ["prefix SK-abcdef", "BEarer abcdef", &"诊".repeat(200)] {
            let body = serde_json::json!({"message":msg}).to_string();
            let error = parse_vision_response(403, body.as_bytes()).unwrap_err();
            assert!(error.chars().count() <= 160 && !error.contains("abcdef"));
        }
    }

    #[test]
    fn strip_think_blocks_handles_unclosed_and_multiple_tags() {
        assert_eq!(strip_think_blocks("<think>a</think>OK<think>b</think>!"), "OK!");
        assert_eq!(strip_think_blocks("Final text<think>truncated reasoning"), "Final text");
        let flag = AtomicBool::new(true);
        let cfg = VisionConfig {
            endpoint: "http://127.0.0.1:1/v1".into(),
            model: "mock-vlm".into(),
            prompt: String::new(),
            api_key: Zeroizing::new(String::new()),
        };
        assert!(recognize_png_bytes_cancelable(&[0u8; 4], &cfg, Some(&flag)).unwrap_err().contains("取消"));
    }
}
