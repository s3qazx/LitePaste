use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::BitmapDecoder;
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

/// 离线 OCR 任务
pub struct OcrJob {
    pub clip_id: i64,
    pub generation: u64,
    pub image_path: PathBuf,
}

/// 启动后台低开销离线 OCR 队列线程（使用 Windows 11 原生 Windows.Media.Ocr）
pub fn spawn_ocr_worker<F>(on_done: F) -> Sender<OcrJob>
where
    F: Fn(i64, u64, String) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<OcrJob>();
    thread::Builder::new()
        .name("litepaste-ocr".into())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }

            let mut engine = None;
            while let Ok(job) = rx.recv() {
                if engine.is_none() { engine = create_ocr_engine().ok(); }
                if let Some(ref engine) = engine {
                    if let Ok(text) = recognize_with_engine(&job.image_path, engine) {
                        let cleaned = text.trim().to_string();
                        if !cleaned.is_empty() {
                            on_done(job.clip_id, job.generation, cleaned);
                        }
                    }
                }
            }
            drop(engine);
            unsafe {
                CoUninitialize();
            }
        })
        .expect("启动 OCR 后台线程失败");
    tx
}

/// 调用 Windows 原生离线 OCR 识别图片文字（零额外模型、用完即释放）
#[allow(dead_code)] // 保留独立调用入口。
pub fn recognize_image_file(path: &Path) -> Result<String, String> {
    recognize_with_engine(path, &create_ocr_engine()?)
}

fn create_ocr_engine() -> Result<OcrEngine, String> {
    // 优先使用用户系统语言（中文 Windows 下原生支持中英混排）
    OcrEngine::TryCreateFromUserProfileLanguages()
        .or_else(|_| {
            let lang = Language::CreateLanguage(&HSTRING::from("zh-Hans-CN"))?;
            OcrEngine::TryCreateFromLanguage(&lang)
        })
        .or_else(|_| {
            let lang = Language::CreateLanguage(&HSTRING::from("en-US"))?;
            OcrEngine::TryCreateFromLanguage(&lang)
        })
        .map_err(|e| format!("初始化 Windows OCR 引擎失败: {e}"))
}

fn recognize_with_engine(path: &Path, engine: &OcrEngine) -> Result<String, String> {
    let _heavy=crate::backup::HEAVY_LOCK.lock().map_err(|e|e.to_string())?;
    let max = OcrEngine::MaxImageDimension().unwrap_or(4096).max(1);
    let mut image = image::open(path).map_err(|e| format!("读取 OCR 图片失败: {e}"))?;
    if image.width() > max {
        let height = ((image.height() as u64 * max as u64) / image.width() as u64).max(1) as u32;
        image = image.resize_exact(max, height, image::imageops::FilterType::Lanczos3);
    }
    let mut output = Vec::new();
    for (top, height) in chunk_ranges(image.height(), max.min(3600)) {
        let chunk = image.crop_imm(0, top, image.width(), height);
        let mut bytes = std::io::Cursor::new(Vec::new());
        chunk.write_to(&mut bytes, image::ImageFormat::Png).map_err(|e| e.to_string())?;
        let lines = recognize_chunk(engine, &bytes.into_inner()).map_err(|e| format!("OCR 分块 {top} 失败: {e}"))?;
        append_lines(&mut output, lines);
    }
    Ok(output.join("\n"))
}

fn recognize_chunk(engine: &OcrEngine, png: &[u8]) -> windows::core::Result<Vec<String>> {
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(png)?;
    writer.StoreAsync()?.get()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    let decoder = BitmapDecoder::CreateAsync(&stream)?.get()?;
    let bitmap = decoder.GetSoftwareBitmapAsync()?.get()?;
    let result = engine.RecognizeAsync(&bitmap)?.get()?;
    let lines = result.Lines()?;
    let mut output = Vec::new();
    for i in 0..lines.Size()? {
        let text = lines.GetAt(i)?.Text()?.to_string_lossy();
        if !text.trim().is_empty() { output.push(text); }
    }
    Ok(output)
}

fn chunk_ranges(height: u32, limit: u32) -> Vec<(u32, u32)> {
    let limit = limit.max(1);
    let overlap = 64.min(limit - 1);
    let mut ranges = Vec::new();
    let mut top = 0;
    while top < height {
        let length = limit.min(height - top);
        ranges.push((top, length));
        if top + length == height { break; }
        top += length - overlap;
    }
    ranges
}

fn append_lines(output: &mut Vec<String>, lines: Vec<String>) {
    let overlap = (1..=output.len().min(lines.len())).rev()
        .find(|&n| output[output.len()-n..] == lines[..n]).unwrap_or(0);
    output.extend(lines.into_iter().skip(overlap));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_image_chunks_cover_tail_with_overlap() {
        assert_eq!(chunk_ranges(8000, 3600), vec![(0,3600),(3536,3600),(7072,928)]);
        assert_eq!(chunk_ranges(50, 3600), vec![(0,50)]);
        assert_eq!(chunk_ranges(3, 1), vec![(0,1),(1,1),(2,1)]);
    }
    #[test]
    fn only_adjacent_boundary_duplicates_are_removed() {
        let mut lines = vec!["a".into(), "b".into(), "c".into()];
        append_lines(&mut lines, vec!["b".into(), "c".into(), "d".into(), "a".into()]);
        assert_eq!(lines, ["a","b","c","d","a"]);
    }
}
