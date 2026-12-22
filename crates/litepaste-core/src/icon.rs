#[allow(dead_code)] // 构建脚本只使用多尺寸入口。
pub fn generate_app_icon_rgba() -> Vec<u8> {
    generate_app_icon_rgba_sized(32)
}

/// 在 32 单位的设计坐标中计算圆角矩形的有符号距离，抗锯齿宽度固定为一个物理像素。
pub fn generate_app_icon_rgba_sized(size: usize) -> Vec<u8> {
    let scale = size as f32 / 32.0;
    let mut rgba = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let u = (x as f32 + 0.5) / scale;
            let v = (y as f32 + 0.5) / scale;
            let distance = |cx: f32, cy: f32, w: f32, h: f32, r: f32| {
                let dx = (u - cx).abs() - w * 0.5 + r;
                let dy = (v - cy).abs() - h * 0.5 + r;
                dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
            };
            let coverage = |d: f32| (0.5 - d * scale).clamp(0.0, 1.0);
            let base = distance(16., 16., 28., 28., 6.5);
            let t = (u * 0.4 + v * 0.6) / 32.;
            let mut rgb = [46., 53., 69.];
            let mut paint = |d, color: [f32; 3]| {
                let a = coverage(d);
                for (c, top) in rgb.iter_mut().zip(color) {
                    *c += (top - *c) * a;
                }
            };
            paint(base + 0.8, [20. + 8. * t, 23. + 9. * t, 29. + 12. * t]);
            let blue = distance(18., 14., 13., 15., 2.1);
            paint(blue, [63., 156., 255.]);
            paint(blue + 0.55, [10., 102., 230.]);
            let paper = distance(14.5, 17.5, 13.5, 15.5, 2.);
            paint(paper, [255.; 3]);
            paint(paper + 0.65, [242., 244., 248.]);
            let weight = if size <= 24 { 2.6 } else { 2. };
            paint(distance(14.5, 15., 7.5, weight, 0.75), [20., 22., 26.]);
            paint(distance(13.5, 20., 5.5, weight, 0.75), [20., 22., 26.]);
            rgba.extend(rgb.map(|c| c.round() as u8));
            rgba.push((coverage(base) * 255.).round() as u8);
        }
    }
    rgba
}

#[allow(dead_code)] // 由 build.rs 编译进 PE 资源。
pub fn build_multi_size_ico() -> Vec<u8> {
    let sizes = [16usize, 24, 32, 48, 64, 256];
    let mut out = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    out.resize(6 + 16 * sizes.len(), 0);
    for (i, size) in sizes.into_iter().enumerate() {
        let stride = size.div_ceil(32) * 4;
        let pixels = generate_app_icon_rgba_sized(size);
        let offset = out.len();
        let len = 40 + pixels.len() + stride * size;
        let entry = &mut out[6 + i * 16..][..16];
        // ICO 用 0 表示 256，DIB 高度包含下半部的 AND mask。
        entry[..8].copy_from_slice(&[size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        entry[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        entry[12..].copy_from_slice(&(offset as u32).to_le_bytes());
        for field in [40, size as u32, 2 * size as u32, (32 << 16) | 1, 0, pixels.len() as u32, 0, 0, 0, 0] {
            out.extend(field.to_le_bytes());
        }
        for row in pixels.chunks_exact(size * 4).rev() {
            for p in row.as_chunks::<4>().0 {
                out.extend([p[2], p[1], p[0], p[3]]);
            }
        }
        let mask = out.len();
        out.resize(offset + len, 0);
        for (y, row) in pixels.chunks_exact(size * 4).rev().enumerate() {
            for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
                if p[3] == 0 { out[mask + y * stride + x / 8] |= 0x80 >> (x % 8); }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_dibs_have_contiguous_offsets_and_padded_masks() {
        let ico = build_multi_size_ico();
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 6, 0]);
        let word = |i: usize| u32::from_le_bytes(ico[i..i+4].try_into().unwrap()) as usize;
        let mut offset = 102;
        for (i, (size, stride)) in [(16usize,4), (24,4), (32,4), (48,8), (64,8), (256,32)].into_iter().enumerate() {
            let entry = 6 + 16 * i;
            let dim = if size == 256 { 0 } else { size as u8 };
            assert_eq!(&ico[entry..entry+8], &[dim, dim, 0, 0, 1, 0, 32, 0]);
            let len = 40 + size * (size * 4 + stride);
            assert_eq!(word(entry + 8), len);
            assert_eq!(word(entry + 12), offset);
            assert_eq!([word(offset), word(offset+4), word(offset+8), word(offset+12)], [40, size, size*2, 0x200001]);
            let mask = offset + 40 + size * size * 4;
            assert_ne!(ico[mask] & 0x80, 0);
            assert_eq!(ico[mask + stride * (size/2) + size/16] & 0x80, 0);
            offset += len;
        }
        assert_eq!(offset, ico.len());
        assert_eq!(generate_app_icon_rgba(), generate_app_icon_rgba_sized(32));
    }
}
