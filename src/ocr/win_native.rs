use std::path::Path;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::BitmapDecoder;
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

/// 初始化 Windows 原生离线 OCR 引擎（优先系统用户语言，回退 zh-Hans-CN / en-US）
pub fn create_ocr_engine() -> Result<OcrEngine, String> {
    OcrEngine::TryCreateFromUserProfileLanguages()
        .or_else(|_| {
            let lang = Language::CreateLanguage(&HSTRING::from("zh-Hans-CN"))?;
            OcrEngine::TryCreateFromLanguage(&lang)
        })
        .or_else(|_| {
            let lang = Language::CreateLanguage(&HSTRING::from("en-US"))?;
            OcrEngine::TryCreateFromLanguage(&lang)
        })
        .map_err(|e| format!("初始化 Windows 原生 OCR 引擎失败: {e}"))
}

/// 使用已初始化的 Windows 原生引擎识别图片文件（支持超长截图自动分块与边界去重）
pub fn recognize_with_engine(path: &Path, engine: &OcrEngine) -> Result<String, String> {
    let _heavy = crate::backup::HEAVY_LOCK.lock().map_err(|e| e.to_string())?;
    let image = image::ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| format!("读取 OCR 图片失败: {e}"))?;
    recognize_dynamic_image(&image, engine)
}

/// 直接识别内存中的 PNG 字节流（用于设置页一键自检）
pub fn recognize_png_bytes(png: &[u8], engine: &OcrEngine) -> Result<String, String> {
    let _heavy = crate::backup::HEAVY_LOCK.lock().map_err(|e| e.to_string())?;
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|e| format!("解码测试图片失败: {e}"))?;
    recognize_dynamic_image(&image, engine)
}

fn recognize_dynamic_image(src: &image::DynamicImage, engine: &OcrEngine) -> Result<String, String> {
    let max = OcrEngine::MaxImageDimension().unwrap_or(4096).max(1);
    let mut image = src.clone();
    if image.width() > max {
        let height = ((image.height() as u64 * max as u64) / image.width() as u64).max(1) as u32;
        image = image.resize_exact(max, height, image::imageops::FilterType::Lanczos3);
    }
    let mut output = Vec::new();
    for (top, height) in chunk_ranges(image.height(), max.min(3600)) {
        let chunk = image.crop_imm(0, top, image.width(), height);
        let mut bytes = std::io::Cursor::new(Vec::new());
        chunk
            .write_to(&mut bytes, image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        let lines = recognize_chunk(engine, &bytes.into_inner())
            .map_err(|e| format!("OCR 分块 {top} 失败: {e}"))?;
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
        if !text.trim().is_empty() {
            output.push(text);
        }
    }
    Ok(output)
}

pub(crate) fn chunk_ranges(height: u32, limit: u32) -> Vec<(u32, u32)> {
    let limit = limit.max(1);
    let overlap = 64.min(limit - 1);
    let mut ranges = Vec::new();
    let mut top = 0;
    while top < height {
        let length = limit.min(height - top);
        ranges.push((top, length));
        if top + length == height {
            break;
        }
        top += length - overlap;
    }
    ranges
}

pub(crate) fn append_lines(output: &mut Vec<String>, lines: Vec<String>) {
    let overlap = (1..=output.len().min(lines.len()))
        .rev()
        .find(|&n| output[output.len() - n..] == lines[..n])
        .unwrap_or(0);
    output.extend(lines.into_iter().skip(overlap));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_image_chunks_cover_tail_with_overlap() {
        assert_eq!(chunk_ranges(8000, 3600), vec![(0, 3600), (3536, 3600), (7072, 928)]);
        assert_eq!(chunk_ranges(50, 3600), vec![(0, 50)]);
        assert_eq!(chunk_ranges(3, 1), vec![(0, 1), (1, 1), (2, 1)]);
    }

    #[test]
    fn only_adjacent_boundary_duplicates_are_removed() {
        let mut lines = vec!["a".into(), "b".into(), "c".into()];
        append_lines(&mut lines, vec!["b".into(), "c".into(), "d".into(), "a".into()]);
        assert_eq!(lines, ["a", "b", "c", "d", "a"]);
    }
}
