use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

use crate::ocr::ppocr::{decode_bounded_path, decode_bounded_png};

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
    recognize_with_engine_cancelable(path, engine, None)
}

pub(crate) fn recognize_with_engine_cancelable(
    path: &Path,
    engine: &OcrEngine,
    cancel: Option<&AtomicBool>,
) -> Result<String, String> {
    check_canceled(cancel)?;
    let image = {
        let _heavy = crate::runtime_state::HEAVY_LOCK.lock().map_err(|e| e.to_string())?;
        decode_bounded_path(path)?
    };
    recognize_dynamic_image(image, engine, cancel)
}

/// 直接识别内存中的 PNG 字节流（用于设置页一键自检）
pub fn recognize_png_bytes(png: &[u8], engine: &OcrEngine) -> Result<String, String> {
    recognize_png_bytes_cancelable(png, engine, None)
}

pub(crate) fn recognize_png_bytes_cancelable(
    png: &[u8],
    engine: &OcrEngine,
    cancel: Option<&AtomicBool>,
) -> Result<String, String> {
    check_canceled(cancel)?;
    let image = {
        let _heavy = crate::runtime_state::HEAVY_LOCK.lock().map_err(|e| e.to_string())?;
        decode_bounded_png(png)?
    };
    recognize_dynamic_image(image, engine, cancel)
}

fn check_canceled(cancel: Option<&AtomicBool>) -> Result<(), String> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        Err("OCR 任务已取消".into())
    } else {
        Ok(())
    }
}

fn flatten_bgra_on_white(pixels: &mut image::RgbaImage) {
    for p in pixels.pixels_mut() {
        let a = p.0[3] as u16;
        if a == 255 {
            p.0.swap(0, 2);
        } else {
            let blend = |c: u8| ((c as u16 * a + 255 * (255 - a)) / 255) as u8;
            let (r, g, b) = (blend(p.0[0]), blend(p.0[1]), blend(p.0[2]));
            p.0 = [b, g, r, 255];
        }
    }
}

fn recognize_dynamic_image(
    mut image: image::DynamicImage,
    engine: &OcrEngine,
    cancel: Option<&AtomicBool>,
) -> Result<String, String> {
    check_canceled(cancel)?;
    let max = OcrEngine::MaxImageDimension().unwrap_or(4096).max(1);
    if image.width() > max {
        let height = ((image.height() as u64 * max as u64) / image.width() as u64).max(1) as u32;
        image = image.resize_exact(max, height, image::imageops::FilterType::Lanczos3);
    }
    let mut pixels = image.into_rgba8();
    let (width, height) = pixels.dimensions();
    if width == 0 || height == 0 || width as u64 * max.min(3600) as u64 * 4 > u32::MAX as u64 {
        return Err("OCR 像素尺寸无效".into());
    }
    let w_i32 = i32::try_from(width).map_err(|_| "OCR 图像宽度超出范围")?;
    // 透明 PNG 合成到白底并原地转换为 BGRA，避免深色文字失真及重复交换通道。
    flatten_bgra_on_white(&mut pixels);
    let stride = width as usize * 4;
    let mut output = Vec::new();
    for (top, rows) in chunk_ranges(height, max.min(3600)) {
        check_canceled(cancel)?;
        let h_i32 = i32::try_from(rows).map_err(|_| "OCR 分块高度超出范围")?;
        let start = top as usize * stride;
        let chunk = pixels.as_raw().get(start..start + rows as usize * stride).ok_or("像素长度异常")?;
        let _heavy = crate::runtime_state::HEAVY_LOCK.lock().map_err(|e| e.to_string())?;
        let lines = recognize_chunk(engine, chunk, w_i32, h_i32)
            .map_err(|e| format!("OCR 分块 {top} 失败: {e}"))?;
        append_lines(&mut output, lines);
    }
    Ok(output.join("\n"))
}

fn recognize_chunk(engine: &OcrEngine, pixels: &[u8], w: i32, h: i32) -> windows::core::Result<Vec<String>> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(pixels)?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(&writer.DetachBuffer()?,
        BitmapPixelFormat::Bgra8, w, h, BitmapAlphaMode::Straight)?;
    let result = engine.RecognizeAsync(&bitmap)?.get()?;
    let lines = result.Lines()?;
    let mut output = Vec::new();
    for i in 0..lines.Size()? {
        let raw = lines.GetAt(i)?.Text()?.to_string_lossy();
        let text = normalize_cjk_ocr_spaces(&raw);
        if !text.trim().is_empty() {
            output.push(text);
        }
    }
    Ok(output)
}

pub(crate) fn is_cjk_script(ch: char) -> bool {
    matches!(
        ch,
        '\u{3040}'..='\u{30FF}'
            | '\u{3100}'..='\u{312F}'
            | '\u{31A0}'..='\u{31BF}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2FA1F}'
            | '\u{30000}'..='\u{323AF}'
    )
}

fn is_cjk_punct(ch: char) -> bool {
    matches!(
        ch,
        '\u{3001}'..='\u{303F}'
            | '\u{FF01}'..='\u{FF0F}'
            | '\u{FF1A}'..='\u{FF20}'
            | '\u{FF3B}'..='\u{FF40}'
            | '\u{FF5B}'..='\u{FF60}'
            | '\u{FFE0}'..='\u{FFE6}'
    )
}

/// 只去掉两侧均为 CJK 的单空格，保留缩进、表格和混排边界。
pub(crate) fn normalize_cjk_ocr_spaces(text: &str) -> String {
    cjk_ocr_chars(text).collect()
}

pub(crate) fn cjk_ocr_chars(text: &str) -> impl Iterator<Item = char> + '_ {
    let cjk = |ch| is_cjk_script(ch) || is_cjk_punct(ch);
    let mut chars = text.chars().peekable();
    let mut prev_cjk = false;
    std::iter::from_fn(move || loop {
        let ch = chars.next()?;
        let omit = ch == ' ' && prev_cjk && chars.peek().copied().is_some_and(cjk);
        prev_cjk = cjk(ch);
        if !omit { return Some(ch); }
    })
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

    #[test]
    fn normalize_cjk_ocr_spaces_strips_cjk_gaps_and_keeps_latin_spaces() {
        assert_eq!(
            normalize_cjk_ocr_spaces("晚 夏 小 梦 一 《 姐 姐 ， 我 也 要 一 起 当 女 仆 吗 ？ （ 江 渝 白"),
            "晚夏小梦一《姐姐，我也要一起当女仆吗？（江渝白"
        );
        assert_eq!(
            normalize_cjk_ocr_spaces("自 动 确 认 收 货 还 剩 6 天 22 小 时\n14 ： 25"),
            "自动确认收货还剩 6 天 22 小时\n14 ： 25"
        );
        assert_eq!(
            normalize_cjk_ocr_spaces("看 看 你 在 Twitter 上 收 到 的 通 知"),
            "看看你在 Twitter 上收到的通知"
        );
        assert_eq!(
            normalize_cjk_ocr_spaces("Failed to fetch\nfunction main() {\n  const x = 1;"),
            "Failed to fetch\nfunction main() {\n  const x = 1;"
        );
        assert_eq!(
            normalize_cjk_ocr_spaces("LITEPASTE 2026\nOCR: 晚 夏\n一  二"),
            "LITEPASTE 2026\nOCR: 晚夏\n一  二"
        );
    }

    #[test]
    fn mixed_scripts_and_alignment_are_lossless() {
        for s in ["오늘 날씨가 좋다", "第 1 章", "A ， B", "  字  字   字\t字\r\n    字", "字 / 字 . 字"] {
            assert_eq!(normalize_cjk_ocr_spaces(s), s);
        }
        assert_eq!(normalize_cjk_ocr_spaces(r"C:\项目 1\新 建.txt"), r"C:\项目 1\新建.txt");
        assert_eq!(normalize_cjk_ocr_spaces("あ ア ㄅ 漢 ， 字"), "あアㄅ漢，字");
    }

    #[test]
    fn bgra_flatten_composites_transparent_onto_white_and_respects_cancel() {
        let mut rgba = image::RgbaImage::new(2, 1);
        rgba.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        rgba.put_pixel(1, 0, image::Rgba([255, 10, 20, 255]));
        flatten_bgra_on_white(&mut rgba);
        assert_eq!(rgba.get_pixel(0, 0).0, [255, 255, 255, 255]);
        assert_eq!(rgba.get_pixel(1, 0).0, [20, 10, 255, 255]);

        let flag = AtomicBool::new(true);
        assert!(check_canceled(Some(&flag)).is_err());
        flag.store(false, Ordering::Relaxed);
        assert!(check_canceled(Some(&flag)).is_ok());
    }
}
