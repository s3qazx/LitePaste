/// 生成 32x32 墨砚矿青几何层叠剪贴板图标 RGBA 像素（零蓝紫霓虹套路，与新 UI 视觉同源）
pub fn generate_app_icon_rgba() -> Vec<u8> {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = (y * SIZE + x) * 4;
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;

            // 圆角墨砚底座 (2..30, r=7.5)
            let dx = (fx - 16.0).abs() - 7.5;
            let dy = (fy - 16.0).abs() - 7.5;
            let dist = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() - 6.5;

            if dist <= 0.75 {
                let aa = (0.75 - dist).clamp(0.0, 1.0);
                // 深墨砚底色 (#11171A -> #182226)
                let t = ((fx * 0.4 + fy * 0.6) / 32.0).clamp(0.0, 1.0);
                let mut r = (17.0 + 7.0 * t) as u8;
                let mut g = (23.0 + 11.0 * t) as u8;
                let mut b = (26.0 + 12.0 * t) as u8;

                // 细微内描边
                if dist > -0.9 {
                    r = 38;
                    g = 52;
                    b = 58;
                }

                // 后景矿青错层纸页 (x: 12..24, y: 7..21)
                let in_back_sheet = (12..24).contains(&x) && (7..21).contains(&y);
                if in_back_sheet {
                    r = 20;
                    g = 184;
                    b = 166; // #14B8A6 Mineral Jade
                }

                // 前景素白主纸页 (x: 8..21, y: 10..25)
                let in_front_sheet = (8..21).contains(&x) && (10..25).contains(&y);
                if in_front_sheet {
                    r = 238;
                    g = 242;
                    b = 243; // #EEF2F3 Crisp Paper
                    // 纸面两条极简墨线
                    let line1 = (11..18).contains(&x) && (14..16).contains(&y);
                    let line2 = (11..16).contains(&x) && (19..21).contains(&y);
                    if line1 || line2 {
                        r = 17;
                        g = 23;
                        b = 26;
                    }
                }

                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = (aa * 255.0) as u8;
            }
        }
    }
    rgba
}

