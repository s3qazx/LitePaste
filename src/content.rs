/// 解析常见 CSS 颜色字面量（#RGB / #RGBA / #RRGGBB / #RRGGBBAA / rgb() / rgba()），用于卡片色块预览
pub fn parse_css_color(raw: &str) -> Option<(u8, u8, u8, u8)> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 128 || s.contains('\n') || s.contains('\r') {
        return None;
    }

    if let Some(hex) = s.strip_prefix('#') {
        let bytes = hex.as_bytes();
        if !bytes.iter().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return match bytes.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some((r, g, b, 255))
            }
            4 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
                Some((r, g, b, a))
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some((r, g, b, 255))
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some((r, g, b, a))
            }
            _ => None,
        };
    }

    let lower = s.to_ascii_lowercase();
    let (name, rest) = lower.split_once('(')?;
    let inner = rest.strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    let alpha = match name { "rgba" | "hsla" => true, "rgb" | "hsl" => false, _ => return None };
    if parts.len() != if alpha { 4 } else { 3 } { return None; }
    let unit = |raw: &str, max: f32| -> Option<f32> {
        let value = raw.parse::<f32>().ok()?;
        (value.is_finite() && (0.0..=max).contains(&value)).then_some(value / max)
    };
    let a = if alpha {
        if let Some(p) = parts[3].strip_suffix('%') { unit(p, 100.0)? } else { unit(parts[3], 1.0)? }
    } else { 1.0 };
    let (r, g, b) = if name.starts_with("hsl") {
        let hue = parts[0].strip_suffix("deg").unwrap_or(parts[0]).parse::<f32>().ok()?;
        if !hue.is_finite() { return None; }
        let sat = unit(parts[1].strip_suffix('%')?, 100.0)?;
        let light = unit(parts[2].strip_suffix('%')?, 100.0)?;
        let h = hue.rem_euclid(360.0) / 60.0;
        let c = (1.0 - (2.0 * light - 1.0).abs()) * sat;
        let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
        let m = light - c / 2.0;
        let (r,g,b) = match h as u8 { 0 => (c,x,0.0), 1 => (x,c,0.0), 2 => (0.0,c,x), 3 => (0.0,x,c), 4 => (x,0.0,c), _ => (c,0.0,x) };
        (r+m,g+m,b+m)
    } else {
        let channel = |p: &str| if let Some(v) = p.strip_suffix('%') { unit(v,100.0) } else { unit(p,255.0) };
        (channel(parts[0])?, channel(parts[1])?, channel(parts[2])?)
    };
    Some(((r*255.0).round() as u8, (g*255.0).round() as u8, (b*255.0).round() as u8, (a*255.0).round() as u8))
}

pub fn detect_text_sub_kind(text: &str) -> &'static str {
    let s = text.trim();
    if s.is_empty() || s.contains(['\n','\r']) { return ""; }
    if !s.chars().any(char::is_whitespace) {
        let lower = s.to_ascii_lowercase();
        if ["http://", "https://", "ftp://", "file://"].iter().any(|p| lower.starts_with(p) && s.len() > p.len())
            || lower.strip_prefix("www.").is_some_and(|tail| tail.split_once('.').is_some_and(|(a,b)| !a.is_empty() && !b.is_empty())) { return "url"; }
        if let Some((local, domain)) = s.split_once('@') {
            if !local.is_empty() && !local.starts_with('.') && !local.ends_with('.') && !local.contains("..")
                && local.chars().all(|c| c.is_ascii_alphanumeric() || "._%+-".contains(c) || ('\u{4e00}'..='\u{9fa5}').contains(&c))
                && domain.contains('.') && domain.split('.').all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))) { return "email"; }
        }
    }
    if parse_css_color(s).is_some() { return "color"; }
    if !s.starts_with(r"\\") && !s.starts_with("//") && std::path::Path::new(s).is_absolute() && std::path::Path::new(s).exists() { return "path"; }
    ""
}
