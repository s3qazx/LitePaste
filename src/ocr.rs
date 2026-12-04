use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::BitmapDecoder;
use windows::Media::Ocr::OcrEngine;
use windows::Storage::{FileAccessMode, StorageFile};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

/// 离线 OCR 任务
pub struct OcrJob {
    pub clip_id: i64,
    pub image_path: PathBuf,
}

/// 启动后台低开销离线 OCR 队列线程（使用 Windows 11 原生 Windows.Media.Ocr）
pub fn spawn_ocr_worker<F>(on_done: F) -> Sender<OcrJob>
where
    F: Fn(i64, String) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<OcrJob>();
    thread::Builder::new()
        .name("litepaste-ocr".into())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }

            while let Ok(job) = rx.recv() {
                if let Ok(text) = recognize_image_file(&job.image_path) {
                    let cleaned = text.trim().to_string();
                    if !cleaned.is_empty() {
                        on_done(job.clip_id, cleaned);
                    }
                }
            }

            unsafe {
                CoUninitialize();
            }
        })
        .expect("启动 OCR 后台线程失败");
    tx
}

/// 调用 Windows 原生离线 OCR 识别图片文字（零额外模型、用完即释放）
pub fn recognize_image_file(path: &Path) -> Result<String, String> {
    let abs = path
        .canonicalize()
        .unwrap_or_else(|_| path.to_path_buf());
    // 去掉 \\?\ 前缀，确保 WinRT StorageFile 可正常打开
    let raw = abs.to_string_lossy();
    let clean_path = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let hpath = HSTRING::from(clean_path);

    let file = StorageFile::GetFileFromPathAsync(&hpath)
        .map_err(|e| format!("StorageFile 失败: {e}"))?
        .get()
        .map_err(|e| format!("打开图片文件失败: {e}"))?;

    let stream = file
        .OpenAsync(FileAccessMode::Read)
        .map_err(|e| format!("OpenAsync 失败: {e}"))?
        .get()
        .map_err(|e| format!("读取图片流失败: {e}"))?;

    let decoder = BitmapDecoder::CreateAsync(&stream)
        .map_err(|e| format!("BitmapDecoder 失败: {e}"))?
        .get()
        .map_err(|e| format!("解码图片失败: {e}"))?;

    let bitmap = decoder
        .GetSoftwareBitmapAsync()
        .map_err(|e| format!("GetSoftwareBitmapAsync 失败: {e}"))?
        .get()
        .map_err(|e| format!("获取 SoftwareBitmap 失败: {e}"))?;

    // 优先使用用户系统语言（中文 Windows 下原生支持中英混排）
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .or_else(|_| {
            let lang = Language::CreateLanguage(&HSTRING::from("zh-Hans-CN"))?;
            OcrEngine::TryCreateFromLanguage(&lang)
        })
        .or_else(|_| {
            let lang = Language::CreateLanguage(&HSTRING::from("en-US"))?;
            OcrEngine::TryCreateFromLanguage(&lang)
        })
        .map_err(|e| format!("初始化 Windows OCR 引擎失败: {e}"))?;

    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| format!("RecognizeAsync 失败: {e}"))?
        .get()
        .map_err(|e| format!("OCR 识别失败: {e}"))?;

    let lines = result
        .Lines()
        .map_err(|e| format!("读取 OCR 行失败: {e}"))?;
    let mut output = String::new();
    let count = lines.Size().unwrap_or(0);
    for i in 0..count {
        if let Ok(line) = lines.GetAt(i) {
            if let Ok(t) = line.Text() {
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str(&t.to_string_lossy());
            }
        }
    }
    Ok(output)
}
