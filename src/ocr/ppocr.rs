use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use image::{imageops::FilterType, DynamicImage, Rgb, RgbImage};

use crate::ocr::ort_ffi::{OrtRuntime, OrtSessionWrap};
use crate::ocr::win_native::{append_lines, chunk_ranges};

const DET_MAX_SIDE: u32 = 960;
const DET_BIN_THRESH: f32 = 0.3;
const DET_BOX_THRESH: f32 = 0.5;
const DET_UNCLIP_RATIO: f32 = 1.6;
const REC_IMG_HEIGHT: u32 = 48;
const REC_MAX_WIDTH: u32 = 2048;
const REC_MIN_SCORE: f32 = 0.45;
const CLS_HEIGHT: u32 = 48;
const CLS_WIDTH: u32 = 192;
const CLS_THRESH: f32 = 0.9;
const CHUNK_HEIGHT: u32 = 1800;

/// 纯 Rust 实现的 PP-OCRv4 / PP-OCRv5 三段式推理流水线（Det + 可选 Cls + Rec）
pub struct PpOcrEngine {
    det: OrtSessionWrap,
    cls: Option<OrtSessionWrap>,
    rec: OrtSessionWrap,
    dict: Vec<String>,
    runtime: Rc<OrtRuntime>,
}

impl PpOcrEngine {
    pub fn load(
        dll_path: &Path,
        det_path: &Path,
        rec_path: &Path,
        cls_path: Option<&Path>,
        dict_path: Option<&Path>,
    ) -> Result<Self, String> {
        let runtime = OrtRuntime::load(dll_path)?;

        let det = runtime
            .create_session(det_path, 2)
            .map_err(|e| format!("加载检测模型失败: {e}"))?;
        let cls = match cls_path {
            Some(p) => Some(
                runtime
                    .create_session(p, 1)
                    .map_err(|e| format!("加载方向分类模型失败: {e}"))?,
            ),
            None => None,
        };
        let rec = runtime
            .create_session(rec_path, 2)
            .map_err(|e| format!("加载识别模型失败: {e}"))?;

        let dict = load_dictionary(dict_path, &rec)?;
        if dict.is_empty() {
            return Err("识别模型缺少有效字符字典（未找到 *dict*/*keys*.txt 且模型无内置 character 元数据）".into());
        }

        Ok(Self {
            det,
            cls,
            rec,
            dict,
            runtime,
        })
    }

    pub fn ort_version(&self) -> &str {
        self.runtime.version()
    }

    pub fn recognize_file(&self, path: &Path) -> Result<String, String> {
        let image = image::ImageReader::open(path)
            .and_then(|r| r.with_guessed_format())
            .map_err(|e| format!("打开图片失败: {e}"))?
            .decode()
            .map_err(|e| format!("解码图片失败: {e}"))?;
        self.recognize_image(&image)
    }

    pub fn recognize_png_bytes(&self, png: &[u8]) -> Result<String, String> {
        let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .map_err(|e| format!("解码 PNG 字节失败: {e}"))?;
        self.recognize_image(&image)
    }

    pub fn recognize_image(&self, src: &DynamicImage) -> Result<String, String> {
        let rgb = flatten_to_rgb(src);
        let mut all_lines = Vec::new();
        for (top, height) in chunk_ranges(rgb.height(), CHUNK_HEIGHT) {
            let chunk = image::imageops::crop_imm(&rgb, 0, top, rgb.width(), height).to_image();
            let lines = self.recognize_chunk(&chunk)?;
            append_lines(&mut all_lines, lines);
        }
        Ok(all_lines.join("\n"))
    }

    fn recognize_chunk(&self, rgb: &RgbImage) -> Result<Vec<String>, String> {
        let boxes = self.detect_boxes(rgb)?;
        if boxes.is_empty() {
            return Ok(Vec::new());
        }
        let mut items = Vec::new();
        for rect in boxes {
            let mut crop = crop_oriented_box(rgb, &rect);
            if crop.width() < 4 || crop.height() < 4 {
                continue;
            }
            if crop.height() as f32 > crop.width() as f32 * 1.5 {
                crop = image::imageops::rotate90(&crop);
            }
            if let Some(ref cls_sess) = self.cls {
                if self.is_upside_down(cls_sess, &crop).unwrap_or(false) {
                    crop = image::imageops::rotate180(&crop);
                }
            }
            if let Ok((text, score)) = self.recognize_line(&crop) {
                let clean = text.trim();
                if !clean.is_empty() && score >= REC_MIN_SCORE {
                    items.push(RecognizedBox {
                        text: clean.to_string(),
                        cx: rect.cx,
                        cy: rect.cy,
                        height: rect.h.min(rect.w).max(8.0),
                        left: rect.min_x(),
                    });
                }
            }
        }
        Ok(group_boxes_into_lines(items))
    }

    fn detect_boxes(&self, rgb: &RgbImage) -> Result<Vec<OrientedBox>, String> {
        let orig_w = rgb.width().max(1);
        let orig_h = rgb.height().max(1);
        let max_side = orig_w.max(orig_h);
        let ratio = if max_side > DET_MAX_SIDE {
            DET_MAX_SIDE as f32 / max_side as f32
        } else {
            1.0
        };
        let target_w = (((orig_w as f32 * ratio) / 32.0).round() as u32 * 32).max(32);
        let target_h = (((orig_h as f32 * ratio) / 32.0).round() as u32 * 32).max(32);
        let resized = if target_w == orig_w && target_h == orig_h {
            rgb.clone()
        } else {
            image::imageops::resize(rgb, target_w, target_h, FilterType::Triangle)
        };

        // PaddleOCR Det 归一化（OpenCV BGR 通道顺序，ImageNet 均值方差）
        let hw = (target_w * target_h) as usize;
        let mut input = vec![0f32; 3 * hw];
        const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
        const STD: [f32; 3] = [0.229, 0.224, 0.225];
        for y in 0..target_h {
            for x in 0..target_w {
                let p = resized.get_pixel(x, y).0;
                let idx = (y * target_w + x) as usize;
                // BGR 顺序对齐 RapidOCR/OpenCV 默认预处理
                input[idx] = (p[2] as f32 / 255.0 - MEAN[0]) / STD[0];
                input[hw + idx] = (p[1] as f32 / 255.0 - MEAN[1]) / STD[1];
                input[2 * hw + idx] = (p[0] as f32 / 255.0 - MEAN[2]) / STD[2];
            }
        }

        let (dims, prob_map) = self
            .det
            .run_f32(&mut input, &[1, 3, target_h as i64, target_w as i64])?;
        let map_h = dims.get(2).copied().unwrap_or(target_h as i64).max(1) as usize;
        let map_w = dims.get(3).copied().unwrap_or(target_w as i64).max(1) as usize;
        let expected_len = map_w
            .checked_mul(map_h)
            .ok_or_else(|| "Det 模型输出维度溢出".to_string())?;
        if prob_map.len() < expected_len {
            return Err("Det 模型输出尺寸异常".into());
        }

        let scale_x = orig_w as f32 / map_w as f32;
        let scale_y = orig_h as f32 / map_h as f32;
        Ok(extract_db_boxes(&prob_map[..expected_len], map_w, map_h, scale_x, scale_y, orig_w, orig_h))
    }

    fn is_upside_down(&self, cls: &OrtSessionWrap, crop: &RgbImage) -> Result<bool, String> {
        let ratio = crop.width() as f32 / crop.height().max(1) as f32;
        let resized_w = ((CLS_HEIGHT as f32 * ratio).ceil() as u32).clamp(1, CLS_WIDTH);
        let resized = image::imageops::resize(crop, resized_w, CLS_HEIGHT, FilterType::Triangle);
        let hw = (CLS_HEIGHT * CLS_WIDTH) as usize;
        let mut input = vec![0f32; 3 * hw];
        for y in 0..CLS_HEIGHT {
            for x in 0..resized_w {
                let p = resized.get_pixel(x, y).0;
                let idx = (y * CLS_WIDTH + x) as usize;
                input[idx] = (p[2] as f32 / 255.0 - 0.5) / 0.5;
                input[hw + idx] = (p[1] as f32 / 255.0 - 0.5) / 0.5;
                input[2 * hw + idx] = (p[0] as f32 / 255.0 - 0.5) / 0.5;
            }
        }
        let (_, probs) = cls.run_f32(&mut input, &[1, 3, CLS_HEIGHT as i64, CLS_WIDTH as i64])?;
        Ok(probs.len() >= 2 && probs[1] > probs[0] && probs[1] > CLS_THRESH)
    }

    fn recognize_line(&self, crop: &RgbImage) -> Result<(String, f32), String> {
        let ratio = crop.width() as f32 / crop.height().max(1) as f32;
        let target_w = ((REC_IMG_HEIGHT as f32 * ratio).ceil() as u32).clamp(16, REC_MAX_WIDTH);
        let resized = image::imageops::resize(crop, target_w, REC_IMG_HEIGHT, FilterType::Triangle);
        let hw = (REC_IMG_HEIGHT * target_w) as usize;
        let mut input = vec![0f32; 3 * hw];
        for y in 0..REC_IMG_HEIGHT {
            for x in 0..target_w {
                let p = resized.get_pixel(x, y).0;
                let idx = (y * target_w + x) as usize;
                input[idx] = (p[2] as f32 / 255.0 - 0.5) / 0.5;
                input[hw + idx] = (p[1] as f32 / 255.0 - 0.5) / 0.5;
                input[2 * hw + idx] = (p[0] as f32 / 255.0 - 0.5) / 0.5;
            }
        }
        let (dims, logits) = self
            .rec
            .run_f32(&mut input, &[1, 3, REC_IMG_HEIGHT as i64, target_w as i64])?;
        if dims.len() != 3 {
            return Err(format!("Rec 模型输出维度异常：{dims:?}"));
        }
        let seq_len = dims[1].max(0) as usize;
        let num_classes = dims[2].max(1) as usize;
        Ok(ctc_greedy_decode(&logits, seq_len, num_classes, &self.dict))
    }
}

fn flatten_to_rgb(src: &DynamicImage) -> RgbImage {
    let rgba = src.to_rgba8();
    let mut rgb = RgbImage::new(rgba.width(), rgba.height());
    for (x, y, p) in rgba.enumerate_pixels() {
        let a = p[3] as u16;
        if a == 255 {
            rgb.put_pixel(x, y, Rgb([p[0], p[1], p[2]]));
        } else {
            // 透明 PNG 截图合成在纯白背景上，避免深色文字在透明底上失真
            let blend = |c: u8| ((c as u16 * a + 255 * (255 - a)) / 255) as u8;
            rgb.put_pixel(x, y, Rgb([blend(p[0]), blend(p[1]), blend(p[2])]));
        }
    }
    rgb
}

fn load_dictionary(dict_path: Option<&Path>, rec: &OrtSessionWrap) -> Result<Vec<String>, String> {
    let raw = if let Some(p) = dict_path {
        fs::read_to_string(p).map_err(|e| format!("读取字典文件失败: {e}"))?
    } else if let Some(meta) = rec.custom_metadata("character") {
        meta
    } else {
        return Ok(Vec::new());
    };
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let chars = raw
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect::<Vec<_>>();
    // 去掉文件末尾因最后一个换行产生的空尾项，但保留中间有意义的字符行
    let mut out = chars;
    if out.last().is_some_and(|s| s.is_empty()) {
        out.pop();
    }
    Ok(out)
}

pub(crate) fn ctc_greedy_decode(
    logits: &[f32],
    seq_len: usize,
    num_classes: usize,
    dict: &[String],
) -> (String, f32) {
    let mut text = String::new();
    let mut score_sum = 0.0f32;
    let mut count = 0usize;
    let mut prev_idx = 0usize;
    let space_idx = dict.len() + 1;

    for t in 0..seq_len {
        let row_start = t * num_classes;
        if row_start + num_classes > logits.len() {
            break;
        }
        let row = &logits[row_start..row_start + num_classes];
        let mut best_idx = 0usize;
        let mut best_val = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            if v > best_val {
                best_val = v;
                best_idx = i;
            }
        }
        if best_idx != 0 && best_idx != prev_idx {
            if best_idx <= dict.len() {
                text.push_str(&dict[best_idx - 1]);
                score_sum += best_val.clamp(0.0, 1.0);
                count += 1;
            } else if best_idx == space_idx && num_classes > dict.len() + 1 {
                text.push(' ');
                score_sum += best_val.clamp(0.0, 1.0);
                count += 1;
            }
        }
        prev_idx = best_idx;
    }
    let avg = if count == 0 { 0.0 } else { score_sum / count as f32 };
    (text, avg)
}

#[derive(Debug, Clone)]
struct OrientedBox {
    cx: f32,
    cy: f32,
    w: f32,
    h: f32,
    angle: f32,
}

impl OrientedBox {
    fn min_x(&self) -> f32 {
        let hw = self.w * 0.5;
        let hh = self.h * 0.5;
        let c = self.angle.cos().abs();
        let s = self.angle.sin().abs();
        self.cx - (hw * c + hh * s)
    }
}

fn extract_db_boxes(
    prob: &[f32],
    w: usize,
    h: usize,
    scale_x: f32,
    scale_y: f32,
    orig_w: u32,
    orig_h: u32,
) -> Vec<OrientedBox> {
    let mut visited = vec![false; w * h];
    let mut queue = VecDeque::new();
    let mut boxes = Vec::new();

    for y in 0..h {
        for x in 0..w {
            let start = y * w + x;
            if visited[start] || prob[start] <= DET_BIN_THRESH {
                continue;
            }
            visited[start] = true;
            queue.push_back((x, y));

            let mut boundary = Vec::new();
            let mut sum_prob = 0.0f32;
            let mut area = 0usize;
            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;

            while let Some((px, py)) = queue.pop_front() {
                area += 1;
                sum_prob += prob[py * w + px];
                min_x = min_x.min(px);
                max_x = max_x.max(px);
                min_y = min_y.min(py);
                max_y = max_y.max(py);

                let mut is_edge = px == 0 || py == 0 || px + 1 == w || py + 1 == h;
                for dy in -1isize..=1 {
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = px as isize + dx;
                        let ny = py as isize + dy;
                        if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                            continue;
                        }
                        let (ux, uy) = (nx as usize, ny as usize);
                        let nidx = uy * w + ux;
                        if prob[nidx] <= DET_BIN_THRESH {
                            is_edge = true;
                        } else if !visited[nidx] {
                            visited[nidx] = true;
                            queue.push_back((ux, uy));
                        }
                    }
                }
                if is_edge {
                    boundary.push((px as f32, py as f32));
                }
            }

            if area < 9 || (max_x - min_x) < 2 || (max_y - min_y) < 2 {
                continue;
            }
            let mean_score = sum_prob / area as f32;
            if mean_score < DET_BOX_THRESH {
                continue;
            }

            let rect = min_area_rect(&boundary);
            let rw = rect.w.max(1.0);
            let rh = rect.h.max(1.0);
            if rw.min(rh) < 3.0 {
                continue;
            }
            // DBNet Unclip：offset = area * unclip_ratio / perimeter
            let offset = (rw * rh) * DET_UNCLIP_RATIO / (2.0 * (rw + rh));
            let expanded_w = (rw + 2.0 * offset) * scale_x;
            let expanded_h = (rh + 2.0 * offset) * scale_y;
            let cx = (rect.cx + 0.5) * scale_x;
            let cy = (rect.cy + 0.5) * scale_y;
            if expanded_w < 4.0 || expanded_h < 4.0 {
                continue;
            }
            boxes.push(OrientedBox {
                cx: cx.clamp(0.0, orig_w as f32),
                cy: cy.clamp(0.0, orig_h as f32),
                w: expanded_w.min(orig_w as f32 * 1.1),
                h: expanded_h.min(orig_h as f32 * 1.1),
                angle: rect.angle,
            });
        }
    }
    boxes
}

fn convex_hull(points: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let mut pts = points.to_vec();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    pts.dedup();
    if pts.len() <= 2 {
        return pts;
    }
    let cross = |o: (f32, f32), a: (f32, f32), b: (f32, f32)| -> f32 {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };
    let mut lower = Vec::new();
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper = Vec::new();
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

fn min_area_rect(points: &[(f32, f32)]) -> OrientedBox {
    let hull = convex_hull(points);
    if hull.len() < 3 {
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &(x, y) in points {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        return OrientedBox {
            cx: (min_x + max_x) * 0.5,
            cy: (min_y + max_y) * 0.5,
            w: (max_x - min_x + 1.0).max(1.0),
            h: (max_y - min_y + 1.0).max(1.0),
            angle: 0.0,
        };
    }

    let mut best_area = f32::INFINITY;
    let mut best = OrientedBox {
        cx: 0.0,
        cy: 0.0,
        w: 1.0,
        h: 1.0,
        angle: 0.0,
    };

    for i in 0..hull.len() {
        let p0 = hull[i];
        let p1 = hull[(i + 1) % hull.len()];
        let dx = p1.0 - p0.0;
        let dy = p1.1 - p0.1;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-5 {
            continue;
        }
        let cos_a = dx / len;
        let sin_a = dy / len;

        let mut min_u = f32::INFINITY;
        let mut max_u = f32::NEG_INFINITY;
        let mut min_v = f32::INFINITY;
        let mut max_v = f32::NEG_INFINITY;
        for &(x, y) in &hull {
            let u = x * cos_a + y * sin_a;
            let v = -x * sin_a + y * cos_a;
            min_u = min_u.min(u);
            max_u = max_u.max(u);
            min_v = min_v.min(v);
            max_v = max_v.max(v);
        }
        let rw = (max_u - min_u + 1.0).max(1.0);
        let rh = (max_v - min_v + 1.0).max(1.0);
        let area = rw * rh;
        if area < best_area {
            best_area = area;
            let cu = (min_u + max_u) * 0.5;
            let cv = (min_v + max_v) * 0.5;
            let cx = cu * cos_a - cv * sin_a;
            let cy = cu * sin_a + cv * cos_a;
            let mut angle = dy.atan2(dx);
            let (mut fw, mut fh) = (rw, rh);
            // 先按 π 规整至 (-π/2, π/2]（避免反向水平边 ±π 被误判为 90° 导致宽高互换）
            while angle > std::f32::consts::FRAC_PI_2 {
                angle -= std::f32::consts::PI;
            }
            while angle <= -std::f32::consts::FRAC_PI_2 {
                angle += std::f32::consts::PI;
            }
            // 再规整至 [-π/4, π/4]，保证 fw 始终沿水平主轴
            if angle > std::f32::consts::FRAC_PI_4 {
                angle -= std::f32::consts::FRAC_PI_2;
                std::mem::swap(&mut fw, &mut fh);
            } else if angle < -std::f32::consts::FRAC_PI_4 {
                angle += std::f32::consts::FRAC_PI_2;
                std::mem::swap(&mut fw, &mut fh);
            }
            best = OrientedBox {
                cx,
                cy,
                w: fw,
                h: fh,
                angle,
            };
        }
    }
    best
}

fn crop_oriented_box(rgb: &RgbImage, rect: &OrientedBox) -> RgbImage {
    let out_w = (rect.w.round() as u32).clamp(1, 4096);
    let out_h = (rect.h.round() as u32).clamp(1, 4096);
    // 水平未倾斜框直接走快速裁剪，避免无谓插值模糊
    if rect.angle.abs() < 0.015 {
        let x0 = (rect.cx - rect.w * 0.5).floor().max(0.0) as u32;
        let y0 = (rect.cy - rect.h * 0.5).floor().max(0.0) as u32;
        let cw = out_w.min(rgb.width().saturating_sub(x0)).max(1);
        let ch = out_h.min(rgb.height().saturating_sub(y0)).max(1);
        return image::imageops::crop_imm(rgb, x0, y0, cw, ch).to_image();
    }

    let mut out = RgbImage::new(out_w, out_h);
    let cos_a = rect.angle.cos();
    let sin_a = rect.angle.sin();
    let half_w = rect.w * 0.5;
    let half_h = rect.h * 0.5;
    let max_x = (rgb.width().saturating_sub(1)) as f32;
    let max_y = (rgb.height().saturating_sub(1)) as f32;

    for oy in 0..out_h {
        let v = oy as f32 + 0.5 - half_h;
        for ox in 0..out_w {
            let u = ox as f32 + 0.5 - half_w;
            let sx = (rect.cx + u * cos_a - v * sin_a).clamp(0.0, max_x);
            let sy = (rect.cy + u * sin_a + v * cos_a).clamp(0.0, max_y);
            out.put_pixel(ox, oy, sample_bilinear(rgb, sx, sy));
        }
    }
    out
}

fn sample_bilinear(rgb: &RgbImage, x: f32, y: f32) -> Rgb<u8> {
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(rgb.width() - 1);
    let y1 = (y0 + 1).min(rgb.height() - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;

    let p00 = rgb.get_pixel(x0, y0).0;
    let p10 = rgb.get_pixel(x1, y0).0;
    let p01 = rgb.get_pixel(x0, y1).0;
    let p11 = rgb.get_pixel(x1, y1).0;

    let mut out = [0u8; 3];
    for c in 0..3 {
        let top = p00[c] as f32 * (1.0 - fx) + p10[c] as f32 * fx;
        let bot = p01[c] as f32 * (1.0 - fx) + p11[c] as f32 * fx;
        out[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
    }
    Rgb(out)
}

struct RecognizedBox {
    text: String,
    cx: f32,
    cy: f32,
    height: f32,
    left: f32,
}

fn group_boxes_into_lines(mut items: Vec<RecognizedBox>) -> Vec<String> {
    items.sort_by(|a, b| a.cy.total_cmp(&b.cy).then_with(|| a.left.total_cmp(&b.left)));
    let mut rows: Vec<Vec<RecognizedBox>> = Vec::new();
    for item in items {
        let same_row = rows.last().is_some_and(|last_row| {
            let avg_y: f32 = last_row.iter().map(|i| i.cy).sum::<f32>() / last_row.len() as f32;
            let avg_h: f32 = last_row.iter().map(|i| i.height).sum::<f32>() / last_row.len() as f32;
            (item.cy - avg_y).abs() <= avg_h.max(item.height) * 0.55
        });
        if same_row {
            rows.last_mut().unwrap().push(item);
        } else {
            rows.push(vec![item]);
        }
    }
    rows.into_iter()
        .map(|mut row| {
            row.sort_by(|a, b| a.left.total_cmp(&b.left).then_with(|| a.cx.total_cmp(&b.cx)));
            row.into_iter().map(|b| b.text).collect::<Vec<_>>().join(" ")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctc_decode_collapses_repeats_and_blanks() {
        let dict: Vec<String> = vec!["L".into(), "i".into(), "t".into(), "e".into()];
        // classes: 0=blank, 1=L, 2=i, 3=t, 4=e, 5=space
        let mut logits = vec![0.0f32; 7 * 6];
        let picks = [(0, 1, 0.95), (1, 1, 0.90), (2, 0, 0.99), (3, 2, 0.85), (4, 3, 0.92), (5, 4, 0.88), (6, 5, 0.80)];
        for (t, c, v) in picks {
            logits[t * 6 + c] = v;
        }
        let (text, score) = ctc_greedy_decode(&logits, 7, 6, &dict);
        assert_eq!(text, "Lite ");
        assert!(score > 0.85);
    }

    #[test]
    fn db_box_extraction_and_line_grouping() {
        let (w, h) = (64, 32);
        let mut prob = vec![0.0f32; w * h];
        for y in 8..16 {
            for x in 6..26 {
                prob[y * w + x] = 0.9;
            }
            for x in 36..56 {
                prob[y * w + x] = 0.85;
            }
        }
        let boxes = extract_db_boxes(&prob, w, h, 2.0, 2.0, 128, 64);
        assert_eq!(boxes.len(), 2);

        // 回归校验：细长水平文本框绝不能因凸包反向边 (±π) 导致宽高互换或左右截断
        let wide_pts = vec![(10.0, 100.0), (410.0, 100.0), (410.0, 120.0), (10.0, 120.0)];
        let rect = min_area_rect(&wide_pts);
        assert!(rect.angle.abs() < 0.02, "angle={}", rect.angle);
        assert!(rect.w > 395.0 && rect.h < 25.0, "w={} h={}", rect.w, rect.h);

        let lines = group_boxes_into_lines(vec![
            RecognizedBox { text: "World".into(), cx: 90.0, cy: 20.0, height: 16.0, left: 70.0 },
            RecognizedBox { text: "Hello".into(), cx: 30.0, cy: 22.0, height: 16.0, left: 10.0 },
            RecognizedBox { text: "Next".into(), cx: 30.0, cy: 52.0, height: 16.0, left: 10.0 },
        ]);
        assert_eq!(lines, vec!["Hello World", "Next"]);
    }
}
