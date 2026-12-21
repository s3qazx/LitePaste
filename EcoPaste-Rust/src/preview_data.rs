//! 预览所需的原图、文件属性及代码颜色全部在后台生成。
use iced::{
    advanced::text::{Highlighter as _, Span},
    highlighter,
    widget::image,
    Color,
};
use litepaste_core::{
    clipboard, content, fs_guard,
    storage::{ClipItem, Storage},
    win_hooks,
};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::{Arc, MutexGuard},
};
use zeroize::Zeroize;

pub fn current(storage: &Storage, generation: u64) -> bool {
    !win_hooks::is_maintenance_paused() && storage.generation() == generation
}

// 与恢复和目录迁移共用 file_gate。排队期间可能刚好完成切库，取锁后再次核对。
pub fn guard(storage: &Storage, generation: u64) -> Result<MutexGuard<'_, ()>, String> {
    let changed = "数据目录正在维护或已切换，请重新打开预览";
    if !current(storage, generation) {
        return Err(changed.into());
    }
    let lock = storage.file_gate.lock().map_err(|e| e.to_string())?;
    if !current(storage, generation) {
        return Err(changed.into());
    }
    Ok(lock)
}

pub struct Document {
    pub item: ClipItem,
    pub view: Viewer,
}

impl Drop for Document {
    fn drop(&mut self) {
        if !self.item.is_sensitive {
            return;
        }
        self.item.content.zeroize();
        self.item.preview.zeroize();
        self.item.ocr_text.zeroize();
        self.item.note.zeroize();
        if let Viewer::Text(text) = &mut self.view {
            text.html.zeroize();
            text.rtf.zeroize();
            for span in &mut text.spans {
                if let Cow::Owned(value) = &mut span.text {
                    value.zeroize();
                }
            }
        }
    }
}

// 不把剪贴板正文、路径或备注写入消息的调试输出。
impl std::fmt::Debug for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Document")
            .field("id", &self.item.id)
            .finish_non_exhaustive()
    }
}

pub enum Viewer {
    Image(Picture),
    Files(Vec<FileRow>),
    Text(TextData),
}

pub struct Picture {
    pub path: PathBuf,
    pub handle: image::Handle,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

pub struct TextData {
    pub html: String,
    pub rtf: String,
    pub language: Option<&'static str>,
    pub lines: usize,
    pub spans: Vec<Span<'static>>,
}

pub struct FileRow {
    pub path: String,
    pub info: Option<String>,
    pub directory: bool,
}

impl FileRow {
    fn new(path: &str) -> Self {
        let file = Path::new(path);
        let metadata = if file.is_absolute() && !fs_guard::is_unc_like(file) {
            std::fs::symlink_metadata(file).ok()
        } else {
            None
        };
        let directory = metadata.as_ref().is_some_and(|m| m.is_dir());
        let info = metadata.map(|m| {
            if directory {
                "文件夹".into()
            } else {
                size_label(m.len())
            }
        });
        Self {
            path: path.to_owned(),
            info,
            directory,
        }
    }
}

pub fn size_label(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1_048_575 => format!("{:.1} KB", bytes as f64 / 1024.0),
        1_048_576..=1_073_741_823 => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
        _ => format!("{:.1} GB", bytes as f64 / 1_073_741_824.0),
    }
}

pub fn load(
    storage: Storage,
    generation: u64,
    id: i64,
    reveal: bool,
    dark: bool,
) -> Result<Option<Arc<Document>>, String> {
    let lock = guard(&storage, generation)?;
    let mut item = storage.get_by_id(id)?.ok_or("记录已不存在")?;
    if item.is_sensitive && !reveal {
        return Ok(None);
    }
    let view = match item.kind.as_str() {
        "image" => {
            let path = storage
                .resolve_image_source_path(&item)
                .ok_or("原图不存在或路径不受信任")?;
            let bytes =
                clipboard::read_image_bytes(&path).map_err(|e| format!("无法读取图片：{e}"))?;
            drop(lock);
            let size = bytes.len();
            let Some(clipboard::ClipboardSnapshot::Image {
                rgba,
                width,
                height,
                ..
            }) = clipboard::image_snapshot(
                bytes,
                String::new(),
                String::new(),
                clipboard::SourceTrust::Authoritative,
            )
            else {
                return Err("图片损坏或尺寸超过限制".into());
            };
            Viewer::Image(Picture {
                path,
                width,
                height,
                bytes: size,
                handle: image::Handle::from_rgba(width, height, rgba),
            })
        }
        "files" => {
            drop(lock);
            Viewer::Files(
                item.content
                    .lines()
                    .filter(|l| !l.is_empty())
                    .map(FileRow::new)
                    .collect(),
            )
        }
        _ => {
            let (html, rtf) = if item.rich_flags != 0 {
                storage.get_rich_payload(id)?
            } else {
                Default::default()
            };
            drop(lock);
            let language = if html.is_empty() && rtf.is_empty() {
                detect_language(&item.content)
            } else {
                None
            };
            if !html.is_empty() {
                let readable = content::format_html_readable(&html);
                if !readable.is_empty() {
                    item.char_count = readable.chars().count() as i32;
                    item.content = readable;
                }
            }
            let lines = item.content.lines().count();
            Viewer::Text(TextData {
                html: String::from_utf8_lossy(&html).into_owned(),
                rtf: String::from_utf8_lossy(&rtf).into_owned(),
                language,
                lines,
                spans: language
                    .map(|token| highlight(&item.content, lines, token, dark))
                    .unwrap_or_default(),
            })
        }
    };
    if !current(&storage, generation) {
        return Err("预览记录已过期".into());
    }
    Ok(Some(Arc::new(Document { item, view })))
}

fn detect_language(value: &str) -> Option<&'static str> {
    let s = value.trim_start();
    let head = &s[..s.char_indices().nth(2048).map_or(s.len(), |(i, _)| i)];
    let lower = head.to_ascii_lowercase();
    if s.starts_with(['{', '['])
        && (head.contains("\":") || head.contains("\" :") || head.starts_with("[{"))
    {
        Some("JSON")
    } else if [
        "fn ",
        "pub fn ",
        "impl ",
        "use std::",
        "use crate::",
        "let mut ",
        "struct ",
        "#[derive(",
    ]
    .iter()
    .any(|p| head.starts_with(p))
        || head.contains("fn main()")
        || head.contains("println!(")
    {
        Some("Rust")
    } else if lower.starts_with('<') && lower.contains('>') {
        Some("HTML")
    } else if [
        "select ",
        "insert into ",
        "update ",
        "delete from ",
        "create table ",
        "alter table ",
        "with ",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
    {
        Some("SQL")
    } else if [
        "#!/bin/",
        "#!/usr/bin/env bash",
        "#!/usr/bin/env sh",
        "echo ",
        "set -e",
        "$ ",
    ]
    .iter()
    .any(|p| head.starts_with(p))
        || head
            .strip_prefix("export ")
            .and_then(|rest| rest.split_whitespace().next())
            .is_some_and(|var| var.contains('='))
    {
        Some("Shell")
    } else if [
        "def ",
        "async def ",
        "from ",
        "import ",
        "print(",
        "#!/usr/bin/env python",
    ]
    .iter()
    .any(|p| head.starts_with(p))
        && !head.contains(" from '")
        && !head.contains(" from \"")
    {
        Some("Python")
    } else if head.starts_with("interface ")
        || head.starts_with("type ")
        || head.contains(": string")
        || head.contains(": number")
        || head.contains(": boolean")
        || head.contains("export interface ")
        || head.starts_with("export type ")
    {
        Some("TypeScript")
    } else if [
        "const ",
        "let ",
        "var ",
        "function ",
        "async function ",
        "export ",
        "import ",
        "console.",
    ]
    .iter()
    .any(|p| head.starts_with(p))
        || head.contains(" => ")
    {
        Some("JavaScript")
    } else if head.contains('{') && head.contains(':') && (head.contains(';') || head.contains('}'))
    {
        Some("CSS")
    } else {
        None
    }
}

fn highlight(code: &str, lines: usize, lang: &str, dark: bool) -> Vec<Span<'static>> {
    let token = match lang {
        "Rust" => "rs",
        "Python" => "py",
        "JavaScript" => "js",
        "TypeScript" => "ts",
        "Shell" => "sh",
        "HTML" => "html",
        "CSS" => "css",
        "SQL" => "sql",
        _ => "json",
    };
    let theme = if dark {
        highlighter::Theme::Base16Ocean
    } else {
        highlighter::Theme::InspiredGitHub
    };
    let mut syntax = highlighter::Highlighter::new(&highlighter::Settings {
        token: token.into(),
        theme,
    });
    let mut spans = Vec::new();
    let width = lines.to_string().len().max(2);
    for (index, line) in code.lines().enumerate() {
        let n = index + 1;
        let prefix = if index == 0 { "" } else { "\n" };
        spans.push(
            Span::new(format!("{prefix}{n:>width$}   ")).color(Color::from_rgb8(128, 143, 161)),
        );
        let mut last = 0;
        for (range, highlight) in syntax.highlight_line(line) {
            if range.start > last {
                spans.push(Span::new(line[last..range.start].to_owned()));
            }
            last = range.end;
            spans.push(Span::new(line[range].to_owned()).color_maybe(highlight.color()));
        }
        if last < line.len() {
            spans.push(Span::new(line[last..].to_owned()));
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_and_numbered_code() {
        for (sample, lang) in [
            ("fn main() {}", "Rust"),
            ("const x = 42;", "JavaScript"),
            ("export const x = { red: 1 };", "JavaScript"),
            ("const x: number = 42;", "TypeScript"),
            ("export interface User { id: number }", "TypeScript"),
            ("def hello():", "Python"),
            (r#"{"answer":42}"#, "JSON"),
            ("SELECT id FROM clips", "SQL"),
            ("#!/bin/bash", "Shell"),
            ("export PATH=/bin", "Shell"),
            ("<p>文字</p>", "HTML"),
            ("p { color: red; }", "CSS"),
        ] {
            assert_eq!(detect_language(sample), Some(lang));
        }
        assert_eq!(detect_language("普通文本"), None);
        let spans = highlight("fn main() {\n    println!(\"你好\");\n}", 3, "Rust", false);
        assert!(spans.len() > 6);
        assert!(spans.iter().any(|s| s.text.contains("你好")));
        assert!(spans.iter().any(|s| s.text.contains(" 3   ")));
    }

    #[test]
    fn offline_files_do_not_probe_unc_shares() {
        let file = FileRow::new(r"\\test.invalid\share\note.txt");
        assert!(file.info.is_none());
        assert!(!file.directory);
        assert_eq!(size_label(1536), "1.5 KB");
    }
}
