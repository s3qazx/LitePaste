use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

use crate::ocr::model_dir::ResolvedModelPack;
use crate::ocr::ppocr::PpOcrEngine;
use crate::ocr::vision::base64_encode;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SEM_FAILCRITICALERRORS: u32 = 0x0001;
const SEM_NOOPENFILEERRORBOX: u32 = 0x8000;
const INIT_TIMEOUT: Duration = Duration::from_secs(30);
const OCR_TIMEOUT: Duration = Duration::from_secs(45);

#[link(name = "kernel32")]
extern "system" {
    fn SetErrorMode(u_mode: u32) -> u32;
}

/// `litepaste.exe --ocr-worker` 子进程主循环：无窗口、无 SQLite、仅通过 stdio JSON Lines 服务
pub fn run_stdio_worker() -> Result<(), Box<dyn std::error::Error>> {
    // 禁止 DLL 缺失时弹出阻塞模态框（如缺少 VC++ 运行库），让 LoadLibraryExW 直接返回错误并回退系统原生 OCR
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX);
    }
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut engine: Option<PpOcrEngine> = None;

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: serde_json::Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                write_json_line(&mut stdout, serde_json::json!({"ok": false, "err": format!("无效请求 JSON: {e}")}))?;
                continue;
            }
        };
        match req["cmd"].as_str().unwrap_or("") {
            "init" => {
                let dll = req["dll"].as_str().unwrap_or("");
                let det = req["det"].as_str().unwrap_or("");
                let rec = req["rec"].as_str().unwrap_or("");
                let cls = req["cls"].as_str().filter(|s| !s.is_empty()).map(Path::new);
                let dict = req["dict"].as_str().filter(|s| !s.is_empty()).map(Path::new);
                engine = None;
                match PpOcrEngine::load(Path::new(dll), Path::new(det), Path::new(rec), cls, dict) {
                    Ok(loaded) => {
                        let ver = loaded.ort_version().to_string();
                        engine = Some(loaded);
                        write_json_line(&mut stdout, serde_json::json!({"ok": true, "ort_version": ver}))?;
                    }
                    Err(e) => {
                        write_json_line(&mut stdout, serde_json::json!({"ok": false, "err": e}))?;
                    }
                }
            }
            "ocr" => {
                let Some(ref loaded) = engine else {
                    write_json_line(&mut stdout, serde_json::json!({"ok": false, "err": "OCR Worker 尚未初始化"}))?;
                    continue;
                };
                let res = if let Some(path) = req["image_path"].as_str().filter(|s| !s.is_empty()) {
                    loaded.recognize_file(Path::new(path))
                } else if let Some(b64) = req["image_base64"].as_str().filter(|s| !s.is_empty()) {
                    base64_decode(b64).and_then(|bytes| loaded.recognize_png_bytes(&bytes))
                } else {
                    Err("缺少 image_path 或 image_base64".into())
                };
                match res {
                    Ok(text) => write_json_line(&mut stdout, serde_json::json!({"ok": true, "text": text}))?,
                    Err(e) => write_json_line(&mut stdout, serde_json::json!({"ok": false, "err": e}))?,
                }
            }
            "quit" => {
                let _ = write_json_line(&mut stdout, serde_json::json!({"ok": true}));
                break;
            }
            other => {
                write_json_line(
                    &mut stdout,
                    serde_json::json!({"ok": false, "err": format!("未知指令: {other}")}),
                )?;
            }
        }
    }
    drop(engine);
    Ok(())
}

fn write_json_line(out: &mut io::Stdout, val: serde_json::Value) -> io::Result<()> {
    let s = serde_json::to_string(&val).unwrap_or_else(|_| r#"{"ok":false,"err":"序列化失败"}"#.into());
    writeln!(out, "{s}")?;
    out.flush()
}

const MAX_WORKER_LINE: u64 = 2 * 1024 * 1024;

fn read_worker_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> io::Result<usize> {
    let n = reader.take(MAX_WORKER_LINE + 1).read_until(b'\n', buf)?;
    if n as u64 > MAX_WORKER_LINE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "OCR Worker 单行响应超过 2 MiB"));
    }
    Ok(n)
}

struct JobGuard(HANDLE);
impl JobGuard {
    fn create_kill_on_close() -> Result<Self, String> {
        unsafe {
            let job = CreateJobObjectW(None, None).map_err(|e| format!("创建 JobObject 失败: {e}"))?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if let Err(e) = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) {
                let _ = CloseHandle(job);
                return Err(format!("配置 JobObject 失败: {e}"));
            }
            Ok(Self(job))
        }
    }

    fn assign(&self, child: &Child) -> Result<(), String> {
        unsafe {
            let proc_handle = HANDLE(child.as_raw_handle().cast());
            AssignProcessToJobObject(self.0, proc_handle)
                .map_err(|e| format!("绑定子进程至 JobObject 失败: {e}"))
        }
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.0.0.is_null() {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerDialect {
    BuiltIn,
    RapidOcrJson,
}

/// 主进程侧托管的外置 OCR Worker（支持内置 `--ocr-worker` 与外部 `RapidOCR-json.exe`）
pub struct ManagedWorker {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout_rx: Receiver<Result<String, String>>,
    _job: JobGuard,
    fingerprint: String,
    dialect: WorkerDialect,
    label: String,
}

impl ManagedWorker {
    /// 启动内置 `litepaste.exe --ocr-worker` 子进程并加载指定 ONNX 模型包
    pub fn spawn_builtin(dll_path: &Path, pack: &ResolvedModelPack, fingerprint: String) -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;
        let mut cmd = Command::new(&exe);
        cmd.arg("--ocr-worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let mut worker = Self::spawn_common(cmd, fingerprint, WorkerDialect::BuiltIn, "本地高精 (PP-OCR)".into())?;
        let init_req = serde_json::json!({
            "cmd": "init",
            "dll": dll_path.to_string_lossy(),
            "det": pack.det_path.to_string_lossy(),
            "rec": pack.rec_path.to_string_lossy(),
            "cls": pack.cls_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "dict": pack.dict_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
        });
        let resp = worker.roundtrip_json(&init_req, INIT_TIMEOUT)?;
        if resp["ok"].as_bool() != Some(true) {
            let err = resp["err"].as_str().unwrap_or("Worker 初始化失败");
            return Err(err.to_string());
        }
        if let Some(ver) = resp["ort_version"].as_str() {
            worker.label = format!("本地高精 (ORT {ver})");
        }
        Ok(worker)
    }

    /// 启动外部 `RapidOCR-json.exe` 子进程，支持可选覆盖模型目录（禁止 UNC 网络路径）
    pub fn spawn_rapidocr_json(
        exe_path: &Path,
        pack: Option<&ResolvedModelPack>,
        fingerprint: String,
    ) -> Result<Self, String> {
        let raw_exe = exe_path.to_string_lossy();
        if raw_exe.starts_with(r"\\") || raw_exe.starts_with("//") {
            return Err("安全限制：外部 RapidOCR-json.exe 禁止使用网络 UNC 路径".into());
        }
        if !exe_path.is_file() {
            return Err(format!("外部 RapidOCR-json.exe 不存在：{}", exe_path.display()));
        }
        let mut cmd = Command::new(exe_path);
        if let Some(dir) = exe_path.parent() {
            cmd.current_dir(dir);
        }
        if let Some(p) = pack {
            cmd.arg("--models").arg(&p.root_dir);
            let rel_or_name = |target: &Path| -> std::ffi::OsString {
                target
                    .strip_prefix(&p.root_dir)
                    .ok()
                    .map(|r| r.as_os_str().to_owned())
                    .or_else(|| target.file_name().map(|n| n.to_owned()))
                    .unwrap_or_default()
            };
            let det = rel_or_name(&p.det_path);
            if !det.is_empty() {
                cmd.arg("--det").arg(det);
            }
            let rec = rel_or_name(&p.rec_path);
            if !rec.is_empty() {
                cmd.arg("--rec").arg(rec);
            }
            if let Some(cls) = p.cls_path.as_deref() {
                let c = rel_or_name(cls);
                if !c.is_empty() {
                    cmd.arg("--cls").arg(c);
                }
            }
            if let Some(dict) = p.dict_path.as_deref() {
                let d = rel_or_name(dict);
                if !d.is_empty() {
                    cmd.arg("--keys").arg(d);
                }
            }
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);

        let worker = Self::spawn_common(
            cmd,
            fingerprint,
            WorkerDialect::RapidOcrJson,
            "外部 RapidOCR-json".into(),
        )?;
        // 等待 RapidOCR-json 输出 "OCR init completed."
        let deadline = std::time::Instant::now() + INIT_TIMEOUT;
        loop {
            let remain = deadline.saturating_duration_since(std::time::Instant::now());
            if remain.is_zero() {
                return Err("等待 RapidOCR-json 初始化超时".into());
            }
            match worker.stdout_rx.recv_timeout(remain) {
                Ok(Ok(line)) => {
                    if line.contains("OCR init completed") {
                        break;
                    }
                }
                Ok(Err(e)) => return Err(format!("RapidOCR-json 启动中断: {e}")),
                Err(_) => return Err("等待 RapidOCR-json 初始化超时".into()),
            }
        }
        Ok(worker)
    }

    fn spawn_common(
        mut cmd: Command,
        fingerprint: String,
        dialect: WorkerDialect,
        label: String,
    ) -> Result<Self, String> {
        let job = JobGuard::create_kill_on_close()?;
        let mut child = cmd.spawn().map_err(|e| format!("启动 OCR Worker 子进程失败: {e}"))?;
        if let Err(e) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        let stdin = child.stdin.take().ok_or("无法接管 Worker stdin")?;
        let stdout = child.stdout.take().ok_or("无法接管 Worker stdout")?;
        let (tx, rx) = mpsc::sync_channel::<Result<String, String>>(2);
        thread::Builder::new()
            .name("litepaste-ocr-pipe".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    // 使用按字节读取 + from_utf8_lossy，避免外部 exe 打印 GBK/非 UTF-8 杂音导致管道中断
                    match read_worker_line(&mut reader, &mut buf) {
                        Ok(0) => {
                            let _ = tx.send(Err("子进程已退出".into()));
                            break;
                        }
                        Ok(_) => {
                            let clean = String::from_utf8_lossy(&buf)
                                .trim_end_matches(['\r', '\n'])
                                .to_string();
                            if tx.send(Ok(clean)).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e.to_string()));
                            break;
                        }
                    }
                }
            })
            .map_err(|e| format!("创建管道监听线程失败: {e}"))?;

        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout_rx: rx,
            _job: job,
            fingerprint,
            dialect,
            label,
        })
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn recognize_file(&mut self, path: &Path) -> Result<String, String> {
        match self.dialect {
            WorkerDialect::BuiltIn => {
                let req = serde_json::json!({"cmd": "ocr", "image_path": path.to_string_lossy()});
                let resp = self.roundtrip_json(&req, OCR_TIMEOUT)?;
                if resp["ok"].as_bool() == Some(true) {
                    Ok(resp["text"].as_str().unwrap_or("").to_string())
                } else {
                    Err(resp["err"].as_str().unwrap_or("OCR 识别失败").to_string())
                }
            }
            WorkerDialect::RapidOcrJson => {
                let req = serde_json::json!({"image_path": path.to_string_lossy()});
                let resp = self.roundtrip_json(&req, OCR_TIMEOUT)?;
                parse_rapidocr_json_response(&resp)
            }
        }
    }

    pub fn recognize_png_bytes(&mut self, png: &[u8]) -> Result<String, String> {
        let b64 = base64_encode(png);
        match self.dialect {
            WorkerDialect::BuiltIn => {
                let req = serde_json::json!({"cmd": "ocr", "image_base64": b64});
                let resp = self.roundtrip_json(&req, OCR_TIMEOUT)?;
                if resp["ok"].as_bool() == Some(true) {
                    Ok(resp["text"].as_str().unwrap_or("").to_string())
                } else {
                    Err(resp["err"].as_str().unwrap_or("OCR 识别失败").to_string())
                }
            }
            WorkerDialect::RapidOcrJson => {
                let req = serde_json::json!({"image_base64": b64});
                let resp = self.roundtrip_json(&req, OCR_TIMEOUT)?;
                parse_rapidocr_json_response(&resp)
            }
        }
    }

    fn roundtrip_json(&mut self, req: &serde_json::Value, timeout: Duration) -> Result<serde_json::Value, String> {
        let line = serde_json::to_string(req).map_err(|e| e.to_string())?;
        let stdin = self.stdin.as_mut().ok_or("Worker 通道已关闭")?;
        writeln!(stdin, "{line}").map_err(|e| format!("写入 Worker 失败: {e}"))?;
        stdin.flush().map_err(|e| format!("刷新 Worker 管道失败: {e}"))?;

        let deadline = std::time::Instant::now() + timeout;
        loop {
            let remain = deadline.saturating_duration_since(std::time::Instant::now());
            if remain.is_zero() {
                return Err("OCR Worker 响应超时".into());
            }
            match self.stdout_rx.recv_timeout(remain) {
                Ok(Ok(raw)) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed) {
                        return Ok(json);
                    }
                }
                Ok(Err(e)) => return Err(format!("OCR Worker 异常退出: {e}")),
                Err(_) => return Err("OCR Worker 响应超时".into()),
            }
        }
    }
}

impl Drop for ManagedWorker {
    fn drop(&mut self) {
        if let Some(mut stdin) = self.stdin.take() {
            if self.dialect == WorkerDialect::BuiltIn {
                let _ = writeln!(stdin, r#"{{"cmd":"quit"}}"#);
                let _ = stdin.flush();
            }
            drop(stdin);
        }
        // 给子进程短暂优雅释放机会，随后强杀确保零泄漏
        for _ in 0..10 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(15));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_rapidocr_json_response(resp: &serde_json::Value) -> Result<String, String> {
    let code = resp["code"].as_i64().unwrap_or(-1);
    if code == 101 {
        // 101 表示图片中未检测到文字
        return Ok(String::new());
    }
    if code != 100 {
        let msg = resp["data"].as_str().or_else(|| resp["err_msg"].as_str()).unwrap_or("未知错误");
        return Err(format!("RapidOCR-json 错误 ({code}): {msg}"));
    }
    let lines = resp["data"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item["text"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(lines.join("\n"))
}

pub(crate) fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err("Base64 长度无效".into());
    }
    let chunks = clean.as_chunks::<4>().0;
    let mut out = Vec::with_capacity(chunks.len() * 3);
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = idx + 1 == chunks.len();
        let a = val(chunk[0]).ok_or("无效 Base64 字符")?;
        let b = val(chunk[1]).ok_or("无效 Base64 字符")?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return Err("无效 Base64 填充".into());
            }
        } else {
            let c = val(chunk[2]).ok_or("无效 Base64 字符")?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] == b'=' {
                if !is_last {
                    return Err("无效 Base64 填充".into());
                }
            } else {
                let d = val(chunk[3]).ok_or("无效 Base64 字符")?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip_and_rapidocr_parse() {
        let sample = b"LitePaste-OCR-Worker-Payload-2026";
        let enc = base64_encode(sample);
        assert_eq!(base64_decode(&enc).unwrap(), sample);

        let ok = serde_json::json!({"code": 100, "data": [{"text": "第一行"}, {"text": "Second"}]});
        assert_eq!(parse_rapidocr_json_response(&ok).unwrap(), "第一行\nSecond");

        let empty = serde_json::json!({"code": 101, "data": "No text"});
        assert_eq!(parse_rapidocr_json_response(&empty).unwrap(), "");

        let err = serde_json::json!({"code": 200, "data": "bad image"});
        assert!(parse_rapidocr_json_response(&err).unwrap_err().contains("bad image"));
    }

    #[test]
    fn rapidocr_missing_exe_returns_error() {
        let missing = std::path::PathBuf::from(r"C:\nonexistent-litepaste\RapidOCR-json.exe");
        assert!(ManagedWorker::spawn_rapidocr_json(&missing, None, "fp".into()).is_err());
    }

    #[test]
    fn job_object_kills_child_immediately_on_close() {
        // 模拟主进程崩溃或被强杀时 OS 关闭 JobObject 句柄：子进程必须在毫秒级同步销毁
        let job = JobGuard::create_kill_on_close().unwrap();
        let mut child = Command::new("cmd.exe")
            .args(["/C", "ping", "-n", "30", "127.0.0.1", ">nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        job.assign(&child).unwrap();
        assert!(child.try_wait().unwrap().is_none(), "子进程应正在运行");
        drop(job);
        let mut exited = false;
        for _ in 0..30 {
            if child.try_wait().unwrap().is_some() {
                exited = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(exited, "JobObject 句柄关闭后子进程必须立即终止，绝不能遗留孤儿进程");
    }

    #[test]
    fn worker_line_limit_stops_unterminated_output() {
        let mut buf = Vec::new();
        let mut lines = &b"{}\nnext\n"[..];
        assert_eq!(read_worker_line(&mut lines, &mut buf).unwrap(), 3);
        buf.clear();
        assert!(read_worker_line(&mut BufReader::new(io::repeat(b'x')), &mut buf).is_err());
        assert_eq!(buf.len() as u64, MAX_WORKER_LINE + 1);
    }
}
