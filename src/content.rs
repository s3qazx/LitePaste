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
    let path = std::path::Path::new(s);
    if !crate::fs_guard::is_unc_like(path) && path.is_absolute() && path.exists() { return "path"; }
    ""
}
/// 仅生成可读文本，不执行 HTML，也不加载外部资源。
pub fn format_html_readable(raw: &[u8]) -> String {
    let text=String::from_utf8_lossy(raw);
    let lower=text.to_ascii_lowercase();
    let start=lower.find("<!--startfragment-->").map(|p|p+20)
        .or_else(||lower.find("<body").and_then(|p|lower[p..].find('>').map(|n|p+n+1))).unwrap_or(0);
    let end=lower[start..].find("<!--endfragment-->").or_else(||lower[start..].find("</body>"))
        .map(|p|start+p).unwrap_or(text.len());
    let text=&text[start..end];
    let mut out=String::new();
    let mut i=0;
    let mut hidden=String::new();
    while i<text.len() {
        let tail=&text[i..];
        if tail.starts_with('<') {
            if let Some(end)=tail.find('>') {
                let tag=tail[1..end].trim().to_ascii_lowercase();
                let name=tag.split_whitespace().next().unwrap_or("").trim_end_matches('/');
                if !tag.ends_with('/') && ["script","style","head"].contains(&name) { hidden=name.into(); }
                else if !hidden.is_empty() { if name.strip_prefix('/')==Some(hidden.as_str()) { hidden.clear(); } }
                else if ["/p","/div","/tr","/h1","/h2","/h3","/h4","/h5","/h6","br","/li"].contains(&name) { out.push('\n'); }
                else if name=="li" { out.push_str("• "); }
                else if name=="/td" || name=="/th" { out.push('\t'); }
                i+=end+1; continue;
            }
        }
        let c=tail.chars().next().unwrap();
        if hidden.is_empty() {
            if c=='&' {
                if let Some(end)=tail.as_bytes().iter().take(13).position(|&b|b==b';') {
                    let entity=tail[1..end].to_ascii_lowercase();
                    let decoded=match entity.as_str() { "nbsp"=>Some(' '),"lt"=>Some('<'),"gt"=>Some('>'),"amp"=>Some('&'),"quot"=>Some('"'),"apos"=>Some('\''),_=>entity.strip_prefix("#x").or_else(||entity.strip_prefix("#X")).and_then(|n|u32::from_str_radix(n,16).ok()).or_else(||entity.strip_prefix('#').and_then(|n|n.parse().ok())).and_then(char::from_u32) };
                    if let Some(c)=decoded { out.push(c); i+=end+1; continue; }
                }
            }
            out.push(c);
        }
        i+=c.len_utf8();
    }
    let mut result=String::new();
    let mut blank=false;
    for line in out.lines() {
        let line=line.trim();
        if line.is_empty() && blank { continue; }
        blank=line.is_empty();
        if !result.is_empty() { result.push('\n'); }
        result.push_str(line);
    }
    result.trim().to_string()
}

#[cfg(test)]
mod html_tests {
    #[test]
    fn color_ranges_and_text_classification() {
        use super::{detect_text_sub_kind, parse_css_color};
        assert_eq!(parse_css_color("#1aF8"), Some((17, 170, 255, 136)));
        assert_eq!(parse_css_color("hsla(-120deg,100%,50%,50%)"), Some((0,0,255,128)));
        for bad in ["#abcdé", "rgb(256,0,0)", "rgba(1,2,3,NaN)", "hsl(inf,0%,0%)"] {
            assert_eq!(parse_css_color(bad), None);
        }
        assert_eq!(detect_text_sub_kind("HTTPS://example.org"), "url");
        assert_eq!(detect_text_sub_kind("用户+test@example.org"), "email");
        assert_eq!(detect_text_sub_kind("a..b@example.org"), "");
        assert_eq!(detect_text_sub_kind("https://example.org\ntext"), "");
        assert_eq!(detect_text_sub_kind("#112233"), "color");
        assert_eq!(detect_text_sub_kind(r"\\?\UNC\offline-host\share\a.txt"), "");
        assert_eq!(detect_text_sub_kind(r"UNC\offline-host\share\a.txt"), "");
    }

    #[test]
    fn self_closing_blocks_and_uppercase_entities() {
        assert_eq!(super::format_html_readable(br#"<script src="x"/><head/><p>A&NBSP;&AMP;B</p>"#),"A &B");
    }
}
