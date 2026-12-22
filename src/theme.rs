//! 石墨深色与素纸浅色共用的语义色和阴影。
use iced::{color, Color, Shadow, Theme, Vector};

// iced_tiny_skia 0.14 的阴影不受局部重绘遮罩限制，移动菜单选区时会反复覆盖未刷新的文字。
// 后端在启动时选定，软件渲染用描边维持层次。
pub fn use_shadows() -> bool {
    static GPU: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *GPU.get_or_init(|| match std::env::var("ICED_BACKEND") {
        Ok(value) => value.split(',').next() == Some("wgpu"),
        Err(_) => std::env::var_os("WGPU_BACKEND").is_some(),
    })
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color,
    pub mica: Color,
    pub sidebar: Color,
    pub surface: Color,
    pub hover: Color,
    pub pill: Color,
    pub text: Color,
    pub muted: Color,
    pub line: Color,
    pub subtle: Color,
    pub accent: Color,
    pub soft: Color,
    pub highlight: Color,
}

pub fn palette(theme: &Theme) -> Palette {
    if theme.extended_palette().is_dark {
        Palette {
            dark: true,
            bg: color!(0x13151B),
            mica: Color::from_rgba8(19, 21, 27, 0.82),
            sidebar: color!(0x181B23),
            surface: color!(0x1C202A),
            hover: color!(0x232836),
            pill: Color::from_rgba8(28, 32, 42, 0.94),
            text: color!(0xF1F5F9),
            muted: color!(0x94A3B8),
            line: color!(0x363D4E),
            subtle: Color::WHITE.scale_alpha(0.07),
            accent: color!(0x3B82F6),
            soft: color!(0x1E2B42),
            highlight: Color::from_rgba8(245, 158, 11, 0.28),
        }
    } else {
        Palette {
            dark: false,
            bg: color!(0xF5F7FB),
            mica: Color::from_rgba8(246, 248, 252, 0.84),
            sidebar: color!(0xEEF1F7),
            surface: Color::WHITE,
            hover: color!(0xF9FBFF),
            pill: Color::WHITE.scale_alpha(0.95),
            text: color!(0x0F172A),
            muted: color!(0x475569),
            line: color!(0xC3CCD9),
            subtle: Color::from_rgba8(15, 23, 42, 0.08),
            accent: color!(0x2563EB),
            soft: color!(0xEDF4FF),
            highlight: Color::from_rgba8(251, 191, 36, 0.42),
        }
    }
}

impl Palette {
    pub fn shadow(self, level: u8) -> Shadow {
        if !use_shadows() {
            return Shadow::default();
        }
        let (alpha, offset, blur_radius) = match level {
            0 => (if self.dark { 0.22 } else { 0.05 }, 2.0, 6.0),
            1 => (if self.dark { 0.38 } else { 0.11 }, 4.0, 14.0),
            _ => (if self.dark { 0.52 } else { 0.16 }, 8.0, 24.0),
        };
        Shadow {
            color: Color::BLACK.scale_alpha(alpha),
            offset: Vector::new(0.0, offset),
            blur_radius,
        }
    }

    pub fn blue(self) -> Color {
        if self.dark {
            color!(0x93C5FD)
        } else {
            self.accent
        }
    }

    pub fn danger(self) -> Color {
        if self.dark {
            color!(0xFCA5A5)
        } else {
            color!(0xDC2626)
        }
    }

    pub fn warning(self) -> Color {
        if self.dark {
            color!(0xFCD34D)
        } else {
            color!(0xD97706)
        }
    }

    pub fn success(self) -> Color {
        if self.dark {
            color!(0x86EFAC)
        } else {
            color!(0x15803D)
        }
    }
}
