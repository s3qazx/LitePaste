pub mod model_dir;
pub mod ort_ffi;
pub mod ppocr;
pub mod vision;
pub mod win_native;
pub mod worker;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Media::Ocr::OcrEngine;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::secrets;
use crate::storage::AppSettings;

/// 外置离线 OCR Worker 空闲 30 秒后自动退出，操作系统 100% 回收推理内存
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OCR_QUEUE: usize = 64;
const MAX_CONSECUTIVE_PRIORITY: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum BackendTag {
    LocalOnnx = 0,
    WinNative = 1,
    OpenAiVision = 2,
}

impl BackendTag {
    fn from_backend(s: &str) -> Self {
        match s {
            "win_native" => Self::WinNative,
            "openai_vision" => Self::OpenAiVision,
            _ => Self::LocalOnnx,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::WinNative,
            2 => Self::OpenAiVision,
            _ => Self::LocalOnnx,
        }
    }
}

struct QueuedCmd {
    cmd: OcrCommand,
    enqueued_backend: BackendTag,
}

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
    ClipSkipped { generation: u64, clip_id: i64, request_id: u64 },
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
    tx: Sender<QueuedCmd>,
    backend: Arc<AtomicU8>,
}

impl OcrHandle {
    pub fn submit_auto(&self, clip_id: i64, generation: u64, image_path: PathBuf, request_id: u64) {
        let enqueued_backend = BackendTag::from_u8(self.backend.load(Ordering::Acquire));
        let _ = self.tx.send(QueuedCmd {
            cmd: OcrCommand::RecognizeClip {
                clip_id,
                generation,
                image_path,
                manual: false,
                request_id,
            },
            enqueued_backend,
        });
    }

    pub fn submit_manual(&self, clip_id: i64, generation: u64, image_path: PathBuf, request_id: u64) {
        let enqueued_backend = BackendTag::from_u8(self.backend.load(Ordering::Acquire));
        let _ = self.tx.send(QueuedCmd {
            cmd: OcrCommand::RecognizeClip {
                clip_id,
                generation,
                image_path,
                manual: true,
                request_id,
            },
            enqueued_backend,
        });
    }

    pub fn run_self_test(&self) {
        let enqueued_backend = BackendTag::from_u8(self.backend.load(Ordering::Acquire));
        let _ = self.tx.send(QueuedCmd {
            cmd: OcrCommand::SelfTest,
            enqueued_backend,
        });
    }

    pub fn update_config(&self, config: OcrConfig) {
        let next_backend = BackendTag::from_backend(&config.backend);
        self.backend.store(next_backend as u8, Ordering::Release);
        let _ = self.tx.send(QueuedCmd {
            cmd: OcrCommand::UpdateConfig(config),
            enqueued_backend: next_backend,
        });
    }

    pub fn shutdown(&self) {
        let enqueued_backend = BackendTag::from_u8(self.backend.load(Ordering::Acquire));
        let _ = self.tx.send(QueuedCmd {
            cmd: OcrCommand::Shutdown,
            enqueued_backend,
        });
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
fn priority(cmd: &OcrCommand) -> u8 {
    match cmd {
        OcrCommand::Shutdown => 0,
        OcrCommand::UpdateConfig(_) => 1,
        OcrCommand::SelfTest | OcrCommand::RecognizeClip { manual: true, .. } => 2,
        OcrCommand::RecognizeClip { .. } => 3,
    }
}

fn should_skip_on_backend_switch(manual: bool, enqueued_backend: BackendTag, current_backend: &str) -> bool {
    // 隐私保护：切到在线 Vision 后绝不将此前在本地/原生模式下入队的自动截图上传至远端
    !manual && current_backend == "openai_vision" && enqueued_backend != BackendTag::OpenAiVision
}

fn enqueue_bounded(queue: &mut VecDeque<QueuedCmd>, item: QueuedCmd, max_len: usize) -> Vec<OcrCommand> {
    let mut dropped = Vec::new();
    let incoming_prio = priority(&item.cmd);
    if queue.len() >= max_len && incoming_prio >= 2 {
        if let Some(pos) = queue.iter().position(|q| priority(&q.cmd) == 3) {
            if let Some(old) = queue.remove(pos) {
                dropped.push(old.cmd);
            }
        } else if incoming_prio == 3 {
            dropped.push(item.cmd);
            return dropped;
        }
    }
    queue.push_back(item);
    dropped
}

fn pick_next_index(queue: &VecDeque<QueuedCmd>, consecutive_priority: &mut usize) -> usize {
    if let Some((idx, _)) = queue.iter().enumerate().find(|(_, q)| priority(&q.cmd) <= 1) {
        return idx;
    }
    if *consecutive_priority >= MAX_CONSECUTIVE_PRIORITY {
        if let Some((idx, _)) = queue.iter().enumerate().find(|(_, q)| priority(&q.cmd) == 3) {
            *consecutive_priority = 0;
            return idx;
        }
    }
    let idx = queue.iter().enumerate().min_by_key(|(_, q)| priority(&q.cmd)).unwrap().0;
    if priority(&queue[idx].cmd) == 2 {
        *consecutive_priority += 1;
    } else {
        *consecutive_priority = 0;
    }
    idx
}

fn emit_skipped(cmd: &OcrCommand, on_event: &impl Fn(OcrEvent)) {
    if let OcrCommand::RecognizeClip {
        clip_id,
        generation,
        request_id,
        ..
    } = cmd
    {
        on_event(OcrEvent::ClipSkipped {
            generation: *generation,
            clip_id: *clip_id,
            request_id: *request_id,
        });
    }
}

fn is_fatal_worker_error(err: &str) -> bool {
    [
        "超时",
        "异常退出",
        "通道已关闭",
        "写入 Worker 失败",
        "刷新 Worker 管道失败",
        "尚未初始化",
        "超过 2 MiB",
    ]
    .iter()
    .any(|needle| err.contains(needle))
}

fn has_custom_local_override(cfg: &OcrConfig) -> bool {
    !cfg.model_dir.trim().is_empty() || !cfg.rapidocr_exe.trim().is_empty()
}

fn should_cancel_active_vision(prev: &OcrConfig, next: &OcrConfig, manual: bool) -> bool {
    !next.enable_ocr
        || next.backend != "openai_vision"
        || prev.vision_url != next.vision_url
        || prev.vision_model != next.vision_model
        || prev.vision_prompt != next.vision_prompt
        || (!manual && !next.vision_auto)
}

enum VisionJobKind {
    Clip {
        clip_id: i64,
        generation: u64,
        manual: bool,
        request_id: u64,
    },
    SelfTest {
        started: Instant,
    },
}

struct ActiveVision {
    cancel: Arc<AtomicBool>,
    done_rx: Receiver<Result<(String, String), String>>,
    handle: thread::JoinHandle<()>,
    kind: VisionJobKind,
}

impl ActiveVision {
    fn is_manual(&self) -> bool {
        match self.kind {
            VisionJobKind::Clip { manual, .. } => manual,
            VisionJobKind::SelfTest { .. } => true,
        }
    }

    fn emit_canceled(&self, reason: &str, on_event: &impl Fn(OcrEvent)) {
        match self.kind {
            VisionJobKind::Clip {
                clip_id,
                generation,
                request_id,
                ..
            } => on_event(OcrEvent::ClipSkipped {
                generation,
                clip_id,
                request_id,
            }),
            VisionJobKind::SelfTest { .. } => on_event(OcrEvent::SelfTestFinished {
                summary: reason.to_string(),
            }),
        }
    }

    fn emit_result(&self, res: Result<(String, String), String>, on_event: &impl Fn(OcrEvent)) {
        match self.kind {
            VisionJobKind::Clip {
                clip_id,
                generation,
                manual,
                request_id,
            } => match res {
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
                    } else {
                        on_event(OcrEvent::ClipSkipped {
                            generation,
                            clip_id,
                            request_id,
                        });
                    }
                }
                Err(error) => on_event(OcrEvent::ClipFailed {
                    clip_id,
                    generation,
                    error,
                    manual,
                    request_id,
                }),
            },
            VisionJobKind::SelfTest { started } => match res {
                Ok((text, engine_label)) => {
                    let ms = started.elapsed().as_millis();
                    on_event(OcrEvent::SelfTestFinished {
                        summary: self_test_summary(&text, &engine_label, ms),
                    });
                }
                Err(e) => on_event(OcrEvent::SelfTestFinished {
                    summary: format!("自检失败：{e}"),
                }),
            },
        }
    }
}

fn wait_stale_vision(
    stale: &mut Option<(Arc<AtomicBool>, thread::JoinHandle<()>)>,
    queue: &mut VecDeque<QueuedCmd>,
    rx: &Receiver<QueuedCmd>,
    on_event: &impl Fn(OcrEvent),
) -> bool {
    loop {
        let finished = stale.as_ref().is_none_or(|(_, h)| h.is_finished());
        if finished {
            if let Some((_, h)) = stale.take() {
                let _ = h.join();
            }
            return true;
        }
        if let Some((cancel, _)) = stale.as_ref() {
            cancel.store(true, Ordering::Relaxed);
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(item) => {
                if matches!(item.cmd, OcrCommand::Shutdown) {
                    queue.push_front(item);
                    return false;
                }
                for dropped in enqueue_bounded(queue, item, MAX_OCR_QUEUE) {
                    emit_skipped(&dropped, on_event);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
}

fn spawn_vision_task(
    cfg: &OcrConfig,
    image_path: Option<PathBuf>,
    png: Option<Vec<u8>>,
    kind: VisionJobKind,
) -> Result<ActiveVision, String> {
    let vcfg = build_vision_config(cfg)?;
    let model_label = format!("Vision ({})", vcfg.model.trim());
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel);
    let (done_tx, done_rx) = mpsc::channel();
    let handle = thread::Builder::new()
        .name("litepaste-vision".into())
        .spawn(move || {
            let res = if let Some(path) = image_path {
                vision::recognize_image_file_cancelable(&path, &vcfg, Some(&cancel_bg))
            } else {
                vision::recognize_png_bytes_cancelable(png.as_deref().unwrap_or(&[]), &vcfg, Some(&cancel_bg))
            }
            .map(|text| (text, model_label));
            let _ = done_tx.send(res);
        })
        .map_err(|e| format!("启动 Vision 请求线程失败: {e}"))?;
    Ok(ActiveVision {
        cancel,
        done_rx,
        handle,
        kind,
    })
}

pub fn spawn_ocr_supervisor<F>(initial: OcrConfig, current: impl Fn(u64,i64,u64) -> bool + Send + 'static, on_event: F) -> OcrHandle
where
    F: Fn(OcrEvent) + Send + 'static,
{
    let backend = Arc::new(AtomicU8::new(BackendTag::from_backend(&initial.backend) as u8));
    let (tx, rx) = mpsc::channel::<QueuedCmd>();
    thread::Builder::new()
        .name("litepaste-ocr".into())
        .spawn(move || {
            let _com = ComGuard::enter_mta();
            let mut cfg = initial;
            let mut win_engine: Option<OcrEngine> = None;
            let mut local_worker: Option<worker::ManagedWorker> = None;
            let mut missing_default_pack: Option<(String, String)> = None;
            let mut stale_vision: Option<(Arc<AtomicBool>, thread::JoinHandle<()>)> = None;
            let mut consecutive_priority = 0usize;
            let mut queue = VecDeque::new();

            loop {
                if stale_vision.as_ref().is_some_and(|(_, h)| h.is_finished()) {
                    if let Some((_, h)) = stale_vision.take() {
                        let _ = h.join();
                    }
                }

                let first = if let Some(item) = queue.pop_front() {
                    item
                } else if local_worker.is_some() {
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

                queue.push_front(first);
                for incoming in rx.try_iter() {
                    for dropped in enqueue_bounded(&mut queue, incoming, MAX_OCR_QUEUE) {
                        emit_skipped(&dropped, &on_event);
                    }
                }
                while queue.len() > MAX_OCR_QUEUE {
                    if let Some(pos) = queue.iter().position(|q| priority(&q.cmd) == 3) {
                        if let Some(old) = queue.remove(pos) {
                            emit_skipped(&old.cmd, &on_event);
                        }
                    } else {
                        break;
                    }
                }
                let index = pick_next_index(&queue, &mut consecutive_priority);
                let queued = queue.remove(index).unwrap();
                let enqueued_backend = queued.enqueued_backend;
                match queued.cmd {
                    OcrCommand::Shutdown => {
                        local_worker = None;
                        if let Some((cancel, _)) = stale_vision.take() {
                            cancel.store(true, Ordering::Relaxed);
                        }
                        for rem in queue.drain(..) {
                            emit_skipped(&rem.cmd, &on_event);
                        }
                        for rem in rx.try_iter() {
                            emit_skipped(&rem.cmd, &on_event);
                        }
                        break;
                    }
                    OcrCommand::UpdateConfig(next) => {
                        if !next.enable_ocr
                            || next.local_fingerprint() != cfg.local_fingerprint()
                            || next.backend != "local_onnx"
                        {
                            local_worker = None;
                            missing_default_pack = None;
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
                        if !current(generation, clip_id, request_id)
                            || should_skip_on_backend_switch(manual, enqueued_backend, &cfg.backend)
                            || (!manual && (!cfg.enable_ocr || (cfg.backend == "openai_vision" && !cfg.vision_auto)))
                        {
                            on_event(OcrEvent::ClipSkipped { generation, clip_id, request_id });
                            continue;
                        }
                        if cfg.backend == "openai_vision" {
                            if !wait_stale_vision(&mut stale_vision, &mut queue, &rx, &on_event) {
                                on_event(OcrEvent::ClipSkipped { generation, clip_id, request_id });
                                for rem in queue.drain(..) {
                                    emit_skipped(&rem.cmd, &on_event);
                                }
                                break;
                            }
                            let kind = VisionJobKind::Clip {
                                clip_id,
                                generation,
                                manual,
                                request_id,
                            };
                            let active = match spawn_vision_task(&cfg, Some(image_path), None, kind) {
                                Ok(a) => a,
                                Err(error) => {
                                    on_event(OcrEvent::ClipFailed {
                                        clip_id,
                                        generation,
                                        error,
                                        manual,
                                        request_id,
                                    });
                                    continue;
                                }
                            };
                            let shutdown = poll_active_vision(
                                active,
                                &mut cfg,
                                &mut local_worker,
                                &mut missing_default_pack,
                                &mut stale_vision,
                                &mut queue,
                                &rx,
                                &on_event,
                            );
                            if shutdown {
                                break;
                            }
                            continue;
                        }
                        match run_clip_ocr_with_cache(
                            &cfg,
                            &image_path,
                            &mut win_engine,
                            &mut local_worker,
                            &mut missing_default_pack,
                        ) {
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
                                } else {
                                    on_event(OcrEvent::ClipSkipped { generation, clip_id, request_id });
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
                        if cfg.backend == "openai_vision" {
                            if !wait_stale_vision(&mut stale_vision, &mut queue, &rx, &on_event) {
                                on_event(OcrEvent::SelfTestFinished {
                                    summary: "自检已取消".into(),
                                });
                                for rem in queue.drain(..) {
                                    emit_skipped(&rem.cmd, &on_event);
                                }
                                break;
                            }
                            let active = match spawn_vision_task(
                                &cfg,
                                None,
                                Some(png),
                                VisionJobKind::SelfTest { started },
                            ) {
                                Ok(a) => a,
                                Err(e) => {
                                    on_event(OcrEvent::SelfTestFinished {
                                        summary: format!("自检失败：{e}"),
                                    });
                                    continue;
                                }
                            };
                            let shutdown = poll_active_vision(
                                active,
                                &mut cfg,
                                &mut local_worker,
                                &mut missing_default_pack,
                                &mut stale_vision,
                                &mut queue,
                                &rx,
                                &on_event,
                            );
                            if shutdown {
                                break;
                            }
                            continue;
                        }
                        match run_png_ocr_with_cache(
                            &cfg,
                            &png,
                            &mut win_engine,
                            &mut local_worker,
                            &mut missing_default_pack,
                        ) {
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
    OcrHandle { tx, backend }
}

#[allow(clippy::too_many_arguments)]
fn poll_active_vision(
    active: ActiveVision,
    cfg: &mut OcrConfig,
    local_worker: &mut Option<worker::ManagedWorker>,
    missing_default_pack: &mut Option<(String, String)>,
    stale_vision: &mut Option<(Arc<AtomicBool>, thread::JoinHandle<()>)>,
    queue: &mut VecDeque<QueuedCmd>,
    rx: &Receiver<QueuedCmd>,
    on_event: &impl Fn(OcrEvent),
) -> bool {
    loop {
        match active.done_rx.recv_timeout(Duration::from_millis(80)) {
            Ok(res) => {
                if !active.cancel.load(Ordering::Relaxed) {
                    active.emit_result(res, on_event);
                }
                let _ = active.handle.join();
                return false;
            }
            Err(RecvTimeoutError::Disconnected) => {
                if !active.cancel.load(Ordering::Relaxed) {
                    active.emit_canceled("Vision 请求中断", on_event);
                }
                let _ = active.handle.join();
                return false;
            }
            Err(RecvTimeoutError::Timeout) => {
                for incoming in rx.try_iter() {
                    for dropped in enqueue_bounded(queue, incoming, MAX_OCR_QUEUE) {
                        emit_skipped(&dropped, on_event);
                    }
                }
                if let Some(pos) = queue.iter().position(|q| matches!(q.cmd, OcrCommand::Shutdown)) {
                    let _ = queue.remove(pos);
                    active.cancel.store(true, Ordering::Relaxed);
                    active.emit_canceled("自检已取消", on_event);
                    *stale_vision = Some((active.cancel, active.handle));
                    for rem in queue.drain(..) {
                        emit_skipped(&rem.cmd, on_event);
                    }
                    for rem in rx.try_iter() {
                        emit_skipped(&rem.cmd, &on_event);
                    }
                    return true;
                }
                if let Some(pos) = queue.iter().position(|q| matches!(q.cmd, OcrCommand::UpdateConfig(_))) {
                    let next_item = queue.remove(pos).unwrap();
                    if let OcrCommand::UpdateConfig(next) = next_item.cmd {
                        let cancel_now = should_cancel_active_vision(cfg, &next, active.is_manual());
                        if !next.enable_ocr
                            || next.local_fingerprint() != cfg.local_fingerprint()
                            || next.backend != "local_onnx"
                        {
                            *local_worker = None;
                            *missing_default_pack = None;
                        }
                        *cfg = next;
                        if cancel_now {
                            active.cancel.store(true, Ordering::Relaxed);
                            active.emit_canceled("自检已取消（配置已变更）", on_event);
                            *stale_vision = Some((active.cancel, active.handle));
                            return false;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
fn run_clip_ocr(
    cfg: &OcrConfig,
    image_path: &Path,
    win_engine: &mut Option<OcrEngine>,
    local_worker: &mut Option<worker::ManagedWorker>,
) -> Result<(String, String), String> {
    let mut cache = None;
    run_clip_ocr_with_cache(cfg, image_path, win_engine, local_worker, &mut cache)
}

fn ensure_local_worker_cached<'a>(
    cfg: &OcrConfig,
    slot: &'a mut Option<worker::ManagedWorker>,
    missing_default_pack: &mut Option<(String, String)>,
) -> Result<&'a mut worker::ManagedWorker, String> {
    let fp = cfg.local_fingerprint();
    if !has_custom_local_override(cfg) {
        if let Some((cached_fp, err)) = missing_default_pack.as_ref() {
            if cached_fp == &fp {
                return Err(err.clone());
            }
        }
    }
    match ensure_local_worker(cfg, slot) {
        Ok(worker) => {
            *missing_default_pack = None;
            Ok(worker)
        }
        Err(err) => {
            if !has_custom_local_override(cfg) {
                *missing_default_pack = Some((fp, err.clone()));
            }
            Err(err)
        }
    }
}

fn combine_fallback_error(primary: String, fallback_err: String) -> String {
    format!("{primary}；Windows 原生回退失败：{fallback_err}")
}

fn run_clip_ocr_with_cache(
    cfg: &OcrConfig,
    image_path: &Path,
    win_engine: &mut Option<OcrEngine>,
    local_worker: &mut Option<worker::ManagedWorker>,
    missing_default_pack: &mut Option<(String, String)>,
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
            // 默认 local_onnx：优先外置离线 Worker，仅在默认随包缺失或 Worker 通信异常时回退 Windows 原生
            match ensure_local_worker_cached(cfg, local_worker, missing_default_pack) {
                Ok(worker) => match worker.recognize_file(image_path) {
                    Ok(text) => Ok((text, worker.label().to_string())),
                    Err(worker_err) => {
                        if !is_fatal_worker_error(&worker_err) {
                            return Err(worker_err);
                        }
                        *local_worker = None;
                        let eng = ensure_win_engine(win_engine)
                            .map_err(|fb| combine_fallback_error(worker_err.clone(), fb))?;
                        let text = win_native::recognize_with_engine(image_path, eng)
                            .map_err(|fb| combine_fallback_error(worker_err, fb))?;
                        Ok((text, "Windows 原生（本地 ONNX 异常回退）".into()))
                    }
                },
                Err(local_err) => {
                    // 显式自定义模型目录或外部 exe 配置错误时直接报错，不静默回退隐藏配置问题
                    if has_custom_local_override(cfg) {
                        return Err(local_err);
                    }
                    let eng = ensure_win_engine(win_engine)
                        .map_err(|fb| combine_fallback_error(local_err.clone(), fb))?;
                    let text = win_native::recognize_with_engine(image_path, eng)
                        .map_err(|fb| combine_fallback_error(local_err, fb))?;
                    Ok((text, "Windows 原生（未检测到离线包自动回退）".into()))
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

#[cfg(test)]
fn run_png_ocr(
    cfg: &OcrConfig,
    png: &[u8],
    win_engine: &mut Option<OcrEngine>,
    local_worker: &mut Option<worker::ManagedWorker>,
) -> Result<(String, String), String> {
    let mut cache = None;
    run_png_ocr_with_cache(cfg, png, win_engine, local_worker, &mut cache)
}

fn run_png_ocr_with_cache(
    cfg: &OcrConfig,
    png: &[u8],
    win_engine: &mut Option<OcrEngine>,
    local_worker: &mut Option<worker::ManagedWorker>,
    missing_default_pack: &mut Option<(String, String)>,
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
        _ => match ensure_local_worker_cached(cfg, local_worker, missing_default_pack) {
            Ok(worker) => match worker.recognize_png_bytes(png) {
                Ok(text) => Ok((text, worker.label().to_string())),
                Err(e) => {
                    if is_fatal_worker_error(&e) {
                        *local_worker = None;
                    }
                    Err(e)
                }
            },
            Err(local_err) => {
                // 若用户显式配置了自定义目录/外部 exe 却配置有误，自检直接报错而非静默隐藏
                if has_custom_local_override(cfg) {
                    return Err(local_err);
                }
                let eng = ensure_win_engine(win_engine)
                    .map_err(|fb| combine_fallback_error(local_err.clone(), fb))?;
                let text = win_native::recognize_png_bytes(png, eng)
                    .map_err(|fb| combine_fallback_error(local_err, fb))?;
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
    fn interactive_jobs_precede_background_recognition() {
        let job = |manual| OcrCommand::RecognizeClip { clip_id: 1, generation: 1, request_id: 2,
            image_path: PathBuf::new(), manual };
        assert!(priority(&job(true)) < priority(&job(false)));
        assert!(priority(&OcrCommand::SelfTest) < priority(&job(false)));
        assert!(priority(&OcrCommand::Shutdown) < priority(&job(true)));
    }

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

    #[test]
    fn backend_switch_skips_queued_local_auto_jobs_for_vision() {
        assert!(should_skip_on_backend_switch(false, BackendTag::LocalOnnx, "openai_vision"));
        assert!(should_skip_on_backend_switch(false, BackendTag::WinNative, "openai_vision"));
        assert!(!should_skip_on_backend_switch(false, BackendTag::OpenAiVision, "openai_vision"));
        assert!(!should_skip_on_backend_switch(true, BackendTag::LocalOnnx, "openai_vision"));
        assert!(!should_skip_on_backend_switch(false, BackendTag::OpenAiVision, "local_onnx"));
    }

    #[test]
    fn queue_fairness_cap_and_shutdown_skip_contract() {
        let make = |id, manual| QueuedCmd {
            cmd: OcrCommand::RecognizeClip {
                clip_id: id,
                generation: 1,
                image_path: PathBuf::new(),
                manual,
                request_id: id as u64,
            },
            enqueued_backend: BackendTag::LocalOnnx,
        };
        let mut q = VecDeque::new();
        assert!(enqueue_bounded(&mut q, make(1, false), 2).is_empty());
        assert!(enqueue_bounded(&mut q, make(2, true), 2).is_empty());
        let dropped = enqueue_bounded(&mut q, make(3, true), 2);
        assert_eq!(dropped.len(), 1);
        assert!(matches!(dropped[0], OcrCommand::RecognizeClip { clip_id: 1, .. }));

        let mut q2 = VecDeque::from([make(10, false), make(11, true), make(12, true), make(13, true), make(14, true)]);
        let mut streak = 0;
        let mut order = Vec::new();
        while !q2.is_empty() {
            let idx = pick_next_index(&q2, &mut streak);
            if let OcrCommand::RecognizeClip { clip_id, .. } = q2.remove(idx).unwrap().cmd {
                order.push(clip_id);
            }
        }
        assert_eq!(order, vec![11, 12, 13, 10, 14]);
    }

    #[test]
    fn worker_error_classification_and_custom_dir_no_fallback() {
        assert!(is_fatal_worker_error("OCR Worker 响应超时"));
        assert!(is_fatal_worker_error("OCR Worker 异常退出: pipe closed"));
        assert!(!is_fatal_worker_error("解码图片失败: corrupt png"));
        assert!(!is_fatal_worker_error("所有文字行推理失败（1/1）：bad output"));

        let cfg = OcrConfig {
            enable_ocr: true,
            backend: "local_onnx".into(),
            model_dir: r"C:\nonexistent-litepaste-model-dir".into(),
            rapidocr_exe: String::new(),
            vision_url: String::new(),
            vision_model: String::new(),
            vision_prompt: String::new(),
            vision_auto: false,
            config_dir: std::env::temp_dir(),
        };
        let mut win_eng = None;
        let mut worker = None;
        let err = run_clip_ocr(&cfg, Path::new("missing.png"), &mut win_eng, &mut worker).unwrap_err();
        assert!(err.contains("不存在"));
        assert!(win_eng.is_none());
        assert!(combine_fallback_error("a".into(), "b".into()).contains("b"));
    }

    #[test]
    fn shutdown_emits_skipped_for_unprocessed_jobs() {
        let dir = std::env::temp_dir().join(format!("litepaste-ocr-shut-{}", std::process::id()));
        let cfg = OcrConfig {
            enable_ocr: true,
            backend: "openai_vision".into(),
            model_dir: String::new(),
            rapidocr_exe: String::new(),
            vision_url: "http://127.0.0.1:1/v1".into(),
            vision_model: "mock".into(),
            vision_prompt: String::new(),
            vision_auto: true,
            config_dir: dir,
        };
        let (ev_tx, ev_rx) = mpsc::channel();
        let handle = spawn_ocr_supervisor(cfg, |_, _, _| true, move |ev| {
            let _ = ev_tx.send(ev);
        });
        handle.submit_auto(99, 1, PathBuf::from("nope.png"), 99);
        handle.shutdown();
        let mut saw_skip_or_fail = false;
        while let Ok(ev) = ev_rx.recv_timeout(Duration::from_secs(2)) {
            if matches!(ev, OcrEvent::ClipSkipped { clip_id: 99, .. } | OcrEvent::ClipFailed { clip_id: 99, .. }) {
                saw_skip_or_fail = true;
                break;
            }
        }
        assert!(saw_skip_or_fail);
    }
}
