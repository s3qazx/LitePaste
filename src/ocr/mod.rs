pub mod model_dir;
pub mod ort_ffi;
pub mod ppocr;
pub mod vision;
pub mod win_native;
pub mod worker;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use windows::Media::Ocr::OcrEngine;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::secrets;
use crate::storage::AppSettings;

/// 外置离线 OCR Worker 空闲 30 秒后自动退出，操作系统 100% 回收推理内存
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// OCR 运行时配置快照
#[derive(Debug, Clone)]
pub struct OcrConfig {
    pub enable_ocr: bool,
    pub backend: String, // "local_onnx" | "win_native" | "openai_vision"
    pub model_dir: String,
    pub rapidocr_exe: String,
    pub vision_url: String,
    pub vision_model: String,
    pub vision_prompt: String,
    pub vision_auto: bool,
    pub config_dir: PathBuf,
}

impl OcrConfig {
    pub fn from_settings(s: &AppSettings, config_dir: PathBuf) -> Self {
        Self {
            enable_ocr: s.enable_ocr,
            backend: s.ocr_backend.clone(),
            model_dir: s.ocr_model_dir.clone(),
            rapidocr_exe: s.ocr_rapidocr_exe.clone(),
            vision_url: s.ocr_vision_url.clone(),
            vision_model: s.ocr_vision_model.clone(),
            vision_prompt: s.ocr_vision_prompt.clone(),
            vision_auto: s.ocr_vision_auto,
            config_dir,
        }
    }

    fn local_fingerprint(&self) -> String {
        format!(
            "{}|{}|{}",
            self.backend,
            self.model_dir.trim(),
            self.rapidocr_exe.trim()
        )
    }
}

/// 推送给后台 OCR 调度线程的指令
pub enum OcrCommand {
    RecognizeClip {
        clip_id: i64,
        generation: u64,
        image_path: PathBuf,
        manual: bool,
        request_id: u64,
    },
    SelfTest,
    UpdateConfig(OcrConfig),
    Shutdown,
}

/// 后台 OCR 线程回传给 UI / 存储层的事件
#[derive(Debug, Clone)]
pub enum OcrEvent {
    ClipSucceeded {
        clip_id: i64,
        generation: u64,
        text: String,
        engine_label: String,
        manual: bool,
        request_id: u64,
    },
    ClipFailed {
        clip_id: i64,
        generation: u64,
        error: String,
        manual: bool,
        request_id: u64,
    },
    SelfTestFinished {
        summary: String,
    },
}

/// 主进程持有的轻量 OCR 调度句柄
#[derive(Clone)]
pub struct OcrHandle {
    tx: Sender<OcrCommand>,
}

impl OcrHandle {
    pub fn submit_auto(&self, clip_id: i64, generation: u64, image_path: PathBuf) {
        let _ = self.tx.send(OcrCommand::RecognizeClip {
            clip_id,
            generation,
            image_path,
            manual: false,
            request_id: 0,
        });
    }

    pub fn submit_manual(&self, clip_id: i64, generation: u64, image_path: PathBuf, request_id: u64) {
        let _ = self.tx.send(OcrCommand::RecognizeClip {
            clip_id,
            generation,
            image_path,
            manual: true,
            request_id,
        });
    }

    pub fn run_self_test(&self) {
        let _ = self.tx.send(OcrCommand::SelfTest);
    }

    pub fn update_config(&self, config: OcrConfig) {
        let _ = self.tx.send(OcrCommand::UpdateConfig(config));
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(OcrCommand::Shutdown);
    }
}

struct ComGuard(bool);
impl ComGuard {
    fn enter_mta() -> Self {
        let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        Self(ok)
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// 启动后台三引擎 OCR 调度线程：
/// - `local_onnx`：按需拉起外置 Worker（空闲 30s 自动退出归零内存），组件缺失时回退 Windows 原生；
/// - `win_native`：直接调用 Windows.Media.Ocr；
/// - `openai_vision`：调用 OpenAI 兼容接口，失败绝不静默混入低阶引擎结果。
pub fn spawn_ocr_supervisor<F>(initial: OcrConfig, on_event: F) -> OcrHandle
where
    F: Fn(OcrEvent) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<OcrCommand>();
    thread::Builder::new()
        .name("litepaste-ocr".into())
        .spawn(move || {
            let _com = ComGuard::enter_mta();
            let mut cfg = initial;
            let mut win_engine: Option<OcrEngine> = None;
            let mut local_worker: Option<worker::ManagedWorker> = None;

            loop {
                let cmd = if local_worker.is_some() {
                    match rx.recv_timeout(WORKER_IDLE_TIMEOUT) {
                        Ok(c) => c,
                        Err(RecvTimeoutError::Timeout) => {
                            // 空闲满 30 秒：立即关闭外置 Worker，操作系统 100% 回收推理内存
                            local_worker = None;
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(c) => c,
                        Err(_) => break,
                    }
                };

                match cmd {
                    OcrCommand::Shutdown => {
                        local_worker = None;
                        break;
                    }
                    OcrCommand::UpdateConfig(next) => {
                        if !next.enable_ocr
                            || next.local_fingerprint() != cfg.local_fingerprint()
                            || next.backend != "local_onnx"
                        {
                            local_worker = None;
                        }
                        cfg = next;
                    }
                    OcrCommand::RecognizeClip {
                        clip_id,
                        generation,
                        image_path,
                        manual,
                        request_id,
                    } => {
                        if !manual && (!cfg.enable_ocr || (cfg.backend == "openai_vision" && !cfg.vision_auto)) {
                            continue;
                        }
                        match run_clip_ocr(&cfg, &image_path, &mut win_engine, &mut local_worker) {
                            Ok((text, engine_label)) => {
                                let cleaned = text.trim().to_string();
                                if !cleaned.is_empty() || manual {
                                    on_event(OcrEvent::ClipSucceeded {
                                        clip_id,
                                        generation,
                                        text: cleaned,
                                        engine_label,
                                        manual,
                                        request_id,
                                    });
                                }
                            }
                            Err(error) => {
                                on_event(OcrEvent::ClipFailed {
                                    clip_id,
                                    generation,
                                    error,
                                    manual,
                                    request_id,
                                });
                            }
                        }
                    }
                    OcrCommand::SelfTest => {
                        let started = Instant::now();
                        let png = generate_self_test_png();
                        match run_png_ocr(&cfg, &png, &mut win_engine, &mut local_worker) {
                            Ok((text, engine_label)) => {
                                let ms = started.elapsed().as_millis();
                                let summary = self_test_summary(&text, &engine_label, ms);
                                on_event(OcrEvent::SelfTestFinished { summary });
                            }
                            Err(e) => {
                                on_event(OcrEvent::SelfTestFinished {
                                    summary: format!("自检失败：{e}"),
                                });
                            }
                        }
                    }
                }
            }

            drop(local_worker);
            drop(win_engine);
        })
        .expect("启动 OCR 后台调度线程失败");
    OcrHandle { tx }
}

fn run_clip_ocr(
    cfg: &OcrConfig,
    image_path: &Path,
    win_engine: &mut Option<OcrEngine>,
    local_worker: &mut Option<worker::ManagedWorker>,
) -> Result<(String, String), String> {
    match cfg.backend.as_str() {
        "win_native" => {
            let eng = ensure_win_engine(win_engine)?;
            let text = win_native::recognize_with_engine(image_path, eng)?;
            Ok((text, "Windows 原生 OCR".into()))
        }
        "openai_vision" => {
            // 显式选定 Vision 接口时绝不静默回退低阶引擎
            let vcfg = build_vision_config(cfg)?;
            let text = vision::recognize_image_file(image_path, &vcfg)?;
            Ok((text, format!("Vision ({})", vcfg.model.trim())))
        }
        _ => {
            // 默认 local_onnx：优先外置离线 Worker，组件缺失或初始化失败时回退 Windows 原生
            match ensure_local_worker(cfg, local_worker) {
                Ok(worker) => match worker.recognize_file(image_path) {
                    Ok(text) => Ok((text, worker.label().to_string())),
                    Err(worker_err) => {
                        *local_worker = None;
                        if let Ok(eng) = ensure_win_engine(win_engine) {
                            if let Ok(text) = win_native::recognize_with_engine(image_path, eng) {
                                return Ok((text, "Windows 原生（本地 ONNX 异常回退）".into()));
                            }
                        }
                        Err(worker_err)
                    }
                },
                Err(local_err) => {
                    if let Ok(eng) = ensure_win_engine(win_engine) {
                        if let Ok(text) = win_native::recognize_with_engine(image_path, eng) {
                            return Ok((text, "Windows 原生（未检测到离线包自动回退）".into()));
                        }
                    }
                    Err(local_err)
                }
            }
        }
    }
}

const FALLBACK: &str = "自检降级（随包 ONNX 不可用，已回退 Windows 原生 OCR）";

fn self_test_summary(text: &str, engine: &str, ms: u128) -> String {
    let degraded = engine == FALLBACK;
    if !text.to_ascii_uppercase().contains("LITEPASTE") && !text.contains("2026") {
        let warning = "自检异常：引擎响应正常但未检出预期测试文字";
        return if degraded { format!("{FALLBACK}，{warning}") } else { warning.into() };
    }
    if degraded {
        return format!("{FALLBACK}（{ms} ms）");
    }
    format!("自检通过：{engine}（{ms} ms）")
}

fn run_png_ocr(
    cfg: &OcrConfig,
    png: &[u8],
    win_engine: &mut Option<OcrEngine>,
    local_worker: &mut Option<worker::ManagedWorker>,
) -> Result<(String, String), String> {
    match cfg.backend.as_str() {
        "win_native" => {
            let eng = ensure_win_engine(win_engine)?;
            let text = win_native::recognize_png_bytes(png, eng)?;
            Ok((text, "Windows 原生 OCR".into()))
        }
        "openai_vision" => {
            let vcfg = build_vision_config(cfg)?;
            let text = vision::recognize_png_bytes(png, &vcfg)?;
            Ok((text, format!("Vision ({})", vcfg.model.trim())))
        }
        _ => match ensure_local_worker(cfg, local_worker) {
            Ok(worker) => match worker.recognize_png_bytes(png) {
                Ok(text) => Ok((text, worker.label().to_string())),
                Err(e) => {
                    *local_worker = None;
                    Err(e)
                }
            },
            Err(local_err) => {
                // 若用户显式配置了自定义目录/外部 exe 却配置有误，自检直接报错而非静默隐藏
                if !cfg.model_dir.trim().is_empty() || !cfg.rapidocr_exe.trim().is_empty() {
                    return Err(local_err);
                }
                let eng = ensure_win_engine(win_engine).map_err(|_| local_err)?;
                let text = win_native::recognize_png_bytes(png, eng)?;
                Ok((text, FALLBACK.into()))
            }
        },
    }
}

fn ensure_win_engine(slot: &mut Option<OcrEngine>) -> Result<&OcrEngine, String> {
    if slot.is_none() {
        *slot = Some(win_native::create_ocr_engine()?);
    }
    slot.as_ref().ok_or_else(|| "Windows OCR 不可用".into())
}

fn ensure_local_worker<'a>(
    cfg: &OcrConfig,
    slot: &'a mut Option<worker::ManagedWorker>,
) -> Result<&'a mut worker::ManagedWorker, String> {
    let fp = cfg.local_fingerprint();
    if slot.as_ref().is_some_and(|w| w.fingerprint() != fp) {
        *slot = None;
    }
    if slot.is_none() {
        let rapid_exe = cfg.rapidocr_exe.trim();
        let spawned = if !rapid_exe.is_empty() {
            let custom_pack = if cfg.model_dir.trim().is_empty() {
                None
            } else {
                Some(model_dir::resolve_model_dir(Path::new(cfg.model_dir.trim()))?)
            };
            worker::ManagedWorker::spawn_rapidocr_json(
                Path::new(rapid_exe),
                custom_pack.as_ref(),
                fp,
            )?
        } else {
            let pack = model_dir::resolve_active_model_pack(&cfg.model_dir)?;
            let dll = model_dir::find_onnxruntime_dll(Some(&pack.root_dir))
                .ok_or_else(|| "未找到 onnxruntime.dll（请检查程序目录 ocr/ 文件夹）".to_string())?;
            worker::ManagedWorker::spawn_builtin(&dll, &pack, fp)?
        };
        *slot = Some(spawned);
    }
    slot.as_mut().ok_or_else(|| "离线 OCR Worker 启动失败".into())
}

fn build_vision_config(cfg: &OcrConfig) -> Result<vision::VisionConfig, String> {
    let origin = vision::endpoint_origin(&cfg.vision_url)?;
    let key = secrets::load_ocr_api_key_for_origin(&cfg.config_dir, &origin)?;
    Ok(vision::VisionConfig {
        endpoint: cfg.vision_url.clone(),
        model: cfg.vision_model.clone(),
        prompt: cfg.vision_prompt.clone(),
        api_key: key,
    })
}

/// 生成用于设置页一键自检的清晰无依赖 PNG 图片（内容："LITEPASTE 2026"）
pub fn generate_self_test_png() -> Vec<u8> {
    const SCALE: u32 = 5;
    const CHAR_W: u32 = 5;
    const CHAR_H: u32 = 7;
    const GAP: u32 = 2;
    const TEXT: &str = "LITEPASTE 2026";
    let pad_x = 36u32;
    let pad_y = 32u32;
    let width = pad_x * 2 + (TEXT.len() as u32) * (CHAR_W + GAP) * SCALE;
    let height = pad_y * 2 + CHAR_H * SCALE;
    let mut img = image::RgbImage::from_pixel(width, height, image::Rgb([255, 255, 255]));

    for (idx, ch) in TEXT.chars().enumerate() {
        let glyph = glyph_5x7(ch);
        let origin_x = pad_x + (idx as u32) * (CHAR_W + GAP) * SCALE;
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..CHAR_W {
                if (bits >> (CHAR_W - 1 - col)) & 1 != 0 {
                    for dy in 0..SCALE {
                        for dx in 0..SCALE {
                            let x = origin_x + col * SCALE + dx;
                            let y = pad_y + (row as u32) * SCALE + dy;
                            if x < width && y < height {
                                img.put_pixel(x, y, image::Rgb([24, 24, 28]));
                            }
                        }
                    }
                }
            }
        }
    }

    let mut buf = std::io::Cursor::new(Vec::new());
    let _ = image::DynamicImage::ImageRgb8(img).write_to(&mut buf, image::ImageFormat::Png);
    buf.into_inner()
}

fn glyph_5x7(c: char) -> [u8; 7] {
    match c {
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'I' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b11111],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_test_png_is_valid_image() {
        let png = generate_self_test_png();
        let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
        assert!(img.width() > 300 && img.height() > 60);
    }

    #[test]
    fn vision_failure_never_falls_back_to_lower_engine() {
        let dir = std::env::temp_dir().join(format!("litepaste-ocr-nofb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = OcrConfig {
            enable_ocr: true,
            backend: "openai_vision".into(),
            model_dir: String::new(),
            rapidocr_exe: String::new(),
            vision_url: "http://127.0.0.1:1/v1/chat/completions".into(),
            vision_model: "mock-vlm".into(),
            vision_prompt: String::new(),
            vision_auto: true,
            config_dir: dir,
        };
        let mut win_eng = None;
        let mut worker = None;
        let png = generate_self_test_png();
        let res = run_png_ocr(&cfg, &png, &mut win_eng, &mut worker);
        assert!(res.is_err());
        assert!(win_eng.is_none(), "Vision 失败时绝不能初始化或回退至 Windows 原生 OCR");
    }

    #[test]
    fn self_test_requires_known_text_and_reports_fallback() {
        for text in ["", "   ", "unrelated"] {
            assert!(self_test_summary(text, "Vision", 5).starts_with("自检异常"));
        }
        for text in ["litepaste", "2026"] {
            assert!(self_test_summary(text, "Vision", 5).starts_with("自检通过"));
            assert!(self_test_summary(text, FALLBACK, 5).starts_with("自检降级"));
        }
        assert!(self_test_summary("", FALLBACK, 5).contains("自检异常"));
    }
}
