//! 列表与窗口的纯展示计算，不依赖图形框架或 Win32 状态。
use crate::storage::{self, AppSettings, ClipItem};
use chrono::{Datelike, Local};
pub fn format_relative_time_at(ts_ms: i64, now: chrono::DateTime<Local>) -> String {
    let diff_sec = ((now.timestamp_millis() - ts_ms) / 1000).max(0);
    if diff_sec < 60 {
        "刚刚".to_string()
    } else if diff_sec < 3600 {
        format!("{}分钟前", diff_sec / 60)
    } else if diff_sec < 86400 {
        format!("{}小时前", diff_sec / 3600)
    } else {
        chrono::DateTime::from_timestamp_millis(ts_ms)
            .map(|dt| { let local = dt.with_timezone(&Local); local.format(if local.year() == now.year() { "%m-%d %H:%M" } else { "%Y-%m-%d %H:%M" }).to_string() })
            .unwrap_or_else(|| "更早".to_string())
    }
}

/// 构造卡片元信息字符串
pub fn format_item_meta(item: &ClipItem) -> String {
    let detail = match item.kind.as_str() {
        "image" => {
            if item.source_app.is_empty() {
                format!("{} × {}", item.width, item.height)
            } else {
                format!("{} · {} × {}", item.source_app, item.width, item.height)
            }
        }
        "files" => {
            if item.source_app.is_empty() {
                format!("{} 个文件", item.char_count)
            } else {
                format!("{} · {} 个文件", item.source_app, item.char_count)
            }
        }
        _ => {
            if item.source_app.is_empty() {
                format!("{} 字符", item.char_count)
            } else {
                format!("{} · {} 字符", item.source_app, item.char_count)
            }
        }
    };
    format!("{detail} · 已使用 {} 次",item.use_count)
}

/// 从全文或 OCR 文本中提取搜索词的精准上下文片段（Unicode 字符安全，不区分大小写）
pub fn extract_match_snippet(content: &str, ocr_text: &str, keyword: &str) -> Option<(String, String, String)> {
    let kw = keyword.trim();
    if kw.is_empty() {
        return None;
    }
    let find_in = |src: &str| -> Option<(String, String, String)> {
        let (start, end) = storage::match_range_icase(src, kw)?;
        let before_start = src[..start].char_indices().rev().nth(11).map_or(0, |(i, _)| i);
        let after_end = src[end..].char_indices().nth(28).map_or(src.len(), |(i, _)| end + i);

        let clean = |slice: &str| -> String {
            let mut s = String::with_capacity(slice.len());
            let mut prev_space = false;
            for ch in slice.chars() {
                if ch == '\r' || ch == '\n' || ch == '\t' || ch == ' ' {
                    if !prev_space {
                        s.push(' ');
                        prev_space = true;
                    }
                } else {
                    s.push(ch);
                    prev_space = false;
                }
            }
            s
        };

        let mut before = clean(&src[before_start..start]);
        if before_start > 0 {
            before = format!("…{}", before.trim_start());
        }
        let hit = src[start..end].to_string();
        let mut after = clean(&src[end..after_end]);
        if after_end < src.len() {
            after.push('…');
        }
        Some((before, hit, after))
    };

    find_in(content).or_else(|| find_in(ocr_text))
}

/// 构造卡片顶栏简洁元信息（含来源应用、类型与摘要度量，敏感记录不暴露正文字符数）
pub fn format_card_meta(item: &ClipItem) -> String {
    let mut meta = match item.kind.as_str() {
        "image" => {
            if item.width > 0 && item.height > 0 {
                format!("{}×{}", item.width, item.height)
            } else {
                "图片".to_string()
            }
        }
        "files" => format!("{} 个文件", item.char_count),
        _ => {
            let kind_label = match item.sub_kind.as_str() {
                "url" => "链接",
                "email" => "邮箱",
                "color" => "颜色",
                "path" => "路径",
                "html" => "HTML",
                "rtf" => "RTF",
                _ => "文本",
            };
            if !item.is_sensitive && item.char_count > 0 && matches!(item.sub_kind.as_str(), "" | "html" | "rtf") {
                format!("{kind_label} · {} 字", item.char_count)
            } else {
                kind_label.to_string()
            }
        }
    };
    if item.rich_flags & 1 != 0 && !meta.contains("HTML") {
        meta.push_str(" · HTML");
    }
    if item.rich_flags & 2 != 0 && !meta.contains("RTF") {
        meta.push_str(" · RTF");
    }
    let source = item.source_app.trim();
    if source.is_empty() {
        meta
    } else {
        format!("{source} · {meta}")
    }
}

pub fn feedback_level(message: &str) -> i32 {
    if ["失败", "错误", "损坏", "拒绝", "无效", "异常", "不可用", "无法", "未能", "超时", "不允许", "不受信任", "不存在"]
        .iter()
        .any(|word| message.contains(word))
    {
        -2
    } else if ["警告", "暂停", "限制", "占用", "冲突", "已阻止", "跳过", "已进入安全模式"]
        .iter()
        .any(|word| message.contains(word))
    {
        -1
    } else {
        i32::from(message.starts_with('✓'))
    }
}

pub fn ocr_summary(text: &str) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut pending_space = false;
    for word in text.split_whitespace() {
        if pending_space {
            if count >= 62 {
                out.push('…');
                return out;
            }
            out.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count >= 62 {
                out.push('…');
                return out;
            }
            out.push(ch);
            count += 1;
        }
        pending_space = true;
    }
    out
}

pub fn popup_geometry(cfg: &AppSettings, (target_x, target_y): (i32, i32),
    [left, top, right, bottom]: [i32; 4], scale: f32, has_caret: bool) -> (i32, i32, i32, i32) {
    let win_w = ((cfg.win_width.max(360) as f32 * scale).round() as i32).min((right - left - 24).max(1));
    let win_h = ((cfg.win_height.max(440) as f32 * scale).round() as i32).min((bottom - top - 24).max(1));
    let (x, y) = match cfg.window_position.as_str() {
        "center" => (left + (right - left - win_w) / 2, top + (bottom - top - win_h) / 2),
        "remember" if cfg.last_x != i32::MIN && cfg.last_y != i32::MIN => (cfg.last_x, cfg.last_y),
        "caret" if has_caret => (target_x, target_y),
        _ => {
            let gap = (12.0 * scale).round() as i32;
            let follow = |at, size, end| if at + gap + size <= end - 12 { at + gap } else { at - gap - size };
            (follow(target_x, win_w, right), follow(target_y, win_h, bottom))
        }
    };
    let pos_x = x.clamp(left + 12, (right - win_w - 12).max(left + 12));
    let pos_y = y.clamp(top + 12, (bottom - win_h - 12).max(top + 12));
    (pos_x, pos_y, win_w, win_h)
}

/// 两个矩形均为物理坐标 [左, 上, 右, 下]，返回伴随窗的物理 (x, y, 宽, 高)。
pub fn companion_window_geometry(
    popup_rect: Option<[i32; 4]>,
    [left, top, right, bottom]: [i32; 4],
    scale: f32,
    desired_dip: (i32, i32),
) -> (i32, i32, i32, i32) {
    let px = |dip: i32| ((dip as f32 * scale).round() as i32).max(1);
    let gap = px(12);
    let width = (right - left).max(1);
    let height = (bottom - top).max(1);
    let w = px(desired_dip.0).min((width - 2 * gap).max(1));
    let h = px(desired_dip.1).min((height - 2 * gap).max(1));
    let center = (left + (width - w) / 2, top + (height - h) / 2, w, h);
    let Some([x0, y0, x1, y1]) = popup_rect else { return center };
    let left_space = x0 - left - 2 * gap;
    let right_space = right - x1 - 2 * gap;
    if left_space.max(right_space) < w {
        return center;
    }
    let x = if left_space > right_space { x0 - gap - w } else { x1 + gap };
    let y = y0 + (y1 - y0 - h) / 2;
    let mx = gap.min((width - w) / 2);
    let my = gap.min((height - h) / 2);
    (x.clamp(left + mx, right - mx - w), y.clamp(top + my, bottom - my - h), w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn companion_uses_the_larger_side_and_the_popup_monitor_dpi() {
        let work = [-2560, -180, 0, 1260];
        let place = |rect| companion_window_geometry(Some(rect), work, 1.5, (680, 540));
        // 150% 缩放，12 DIP 的停靠间隔与最小边距均为 18 个物理像素。
        assert_eq!(place([-600, -180, -30, 720]), (-1638, -135, 1020, 810));
        assert_eq!(place([-2500, 500, -1930, 1400]), (-1912, 432, 1020, 810));
        let wide = [0, 0, 3200, 1440];
        for (x, expected) in [(1200, 1592), (1600, 908)] {
            let popup = Some([x, 40, x + 380, 640]);
            assert_eq!(companion_window_geometry(popup, wide, 1., (680, 540)),
                       (expected, 70, 680, 540));
        }
    }

    #[test]
    fn companion_centers_when_neither_side_fits_and_respects_work_area() {
        let work = [100, 30, 1380, 750];
        let centered = (350, 110, 780, 560);
        assert_eq!(companion_window_geometry(None, work, 1., (780, 560)), centered);
        assert_eq!(companion_window_geometry(Some([500, 90, 880, 690]), work, 1., (780, 560)), centered);
        assert_eq!(companion_window_geometry(None, work, 2., (780, 560)), (124, 54, 1232, 672));
        assert_eq!(companion_window_geometry(Some([0, 0, 380, 600]),
                       [0, 0, 1084, 720], 1., (680, 540)), (392, 30, 680, 540));
    }

    #[test]
    fn summary_and_follow_geometry_respect_bounds() {
        assert_eq!(ocr_summary(" a\n 字\t b "), "a 字 b");
        assert_eq!(ocr_summary(&"字".repeat(62)), "字".repeat(62));
        assert_eq!(ocr_summary(&"字".repeat(63)), format!("{}…", "字".repeat(62)));
        assert_eq!(ocr_summary(&format!("{} b", "a".repeat(62))), format!("{}…", "a".repeat(62)));
        assert_eq!(ocr_summary(&format!("{} b", "a".repeat(61))), format!("{} …", "a".repeat(61)));
        let (b, h, a) = extract_match_snippet(&format!("{}Hit{}", "前".repeat(12), "后".repeat(28)), "", "hit").unwrap();
        assert_eq!((b, h, a), ("前".repeat(12), "Hit".to_string(), "后".repeat(28)));
        let (b, h, a) = extract_match_snippet(&format!("{}Hit{}", "前".repeat(13), "后".repeat(29)), "", "hit").unwrap();
        assert_eq!((b, h, a), (format!("…{}", "前".repeat(12)), "Hit".to_string(), format!("{}…", "后".repeat(28))));
        let cfg = AppSettings { window_position: "follow".into(), ..Default::default() };
        let (x,y,w,h) = popup_geometry(&cfg, (100,100), [0,0,3000,3000], 1.5, false);
        assert_eq!((x,y), (118,118));
        assert_eq!(popup_geometry(&cfg, (2990,2990), [0,0,3000,3000], 1.5, false), (2972-w,2972-h,w,h));
        assert_eq!(popup_geometry(&cfg, (-10, 10), [-400, 0, 0, 480], 1.5, false), (-388, 12, 376, 456));
    }

    #[test]
    fn feedback_levels_and_card_meta_follow_semantic_contract() {
        for msg in ["查询失败", "错误", "文件损坏", "已拒绝", "参数无效", "内部异常", "不可用"] {
            assert_eq!(feedback_level(msg), -2, "{msg}");
        }
        for msg in ["警告", "已暂停", "安全限制", "被占用", "冲突", "已阻止", "已跳过"] {
            assert_eq!(feedback_level(msg), -1, "{msg}");
        }
        assert_eq!(feedback_level("正在检查更新…"), 0);
        assert_eq!(feedback_level(""), 0);
        assert_eq!(feedback_level("✓ 已保存"), 1);

        let base = ClipItem {
            id: 1, hash: String::new(), kind: "text".into(), content: String::new(),
            preview: String::new(), sub_kind: String::new(), note: String::new(),
            source_exe: String::new(), match_source: String::new(), ocr_text: String::new(),
            image_path: String::new(), thumb_path: String::new(), width: 0, height: 0,
            char_count: 128, source_app: " VS Code ".into(), pinned: false, top_pinned: false,
            group_id: 0, group_name: String::new(), use_count: 0, rich_flags: 0,
            is_sensitive: false, hash_ver: 2, updated_at: 0,
        };
        assert_eq!(format_card_meta(&base), "VS Code · 文本 · 128 字");
        let sensitive = ClipItem { is_sensitive: true, ..base.clone() };
        assert_eq!(format_card_meta(&sensitive), "VS Code · 文本");
        let rich = ClipItem { rich_flags: 1, source_app: String::new(), ..base.clone() };
        assert_eq!(format_card_meta(&rich), "文本 · 128 字 · HTML");
        let img = ClipItem { kind: "image".into(), width: 1920, height: 1080, source_app: "Snipaste".into(), ..base };
        assert_eq!(format_card_meta(&img), "Snipaste · 1920×1080");
    }
}
