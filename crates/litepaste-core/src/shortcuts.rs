use std::sync::atomic::{AtomicU32, Ordering};

pub const MOD_ALT: u32 = 1;
pub const MOD_CTRL: u32 = 2;
pub const MOD_SHIFT: u32 = 4;
pub const MOD_WIN: u32 = 8;
const MOD_CTRL_SHIFT: u32 = MOD_CTRL | MOD_SHIFT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyCombo {
    pub modifiers: u32,
    pub key: u32,
}

impl KeyCombo {
    pub const fn encode(self) -> u32 {
        if self.key == 0 {
            0
        } else {
            (self.key & 0xFF) | ((self.modifiers & 0x0F) << 8)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutScope {
    Global,
    Panel,
}

#[derive(Clone, Copy, Debug)]
pub struct ShortcutSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub default_combo: &'static str,
    pub scope: ShortcutScope,
    pub required: bool,
}

pub const GLOBAL_SPECS: [ShortcutSpec; 3] = [
    ShortcutSpec {
        id: "wake",
        label: "呼出 / 收起面板",
        default_combo: "Win+V",
        scope: ShortcutScope::Global,
        required: true,
    },
    ShortcutSpec {
        id: "settings",
        label: "打开偏好设置",
        default_combo: "Alt+X",
        scope: ShortcutScope::Global,
        required: false,
    },
    ShortcutSpec {
        id: "pause_capture",
        label: "全局暂停 / 恢复监听",
        default_combo: "",
        scope: ShortcutScope::Global,
        required: false,
    },
];

pub const PANEL_SPECS: [ShortcutSpec; 14] = [
    ShortcutSpec {
        id: "paste_plain",
        label: "纯文本 / 路径粘贴",
        default_combo: "Ctrl+Enter",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "copy_only",
        label: "仅复制当前记录",
        default_combo: "Ctrl+C",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "preview",
        label: "预览详情与备注",
        default_combo: "Space",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "toggle_pin",
        label: "加入 / 取消收藏",
        default_combo: "Ctrl+D",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "toggle_top_pin",
        label: "列表置顶 / 取消置顶",
        default_combo: "Ctrl+T",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "edit_note",
        label: "编辑记录备注",
        default_combo: "Ctrl+M",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "ext_action",
        label: "打开链接 / 定位 / 另存图片",
        default_combo: "Ctrl+O",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "delete_item",
        label: "删除当前记录",
        default_combo: "Delete",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "undo_delete",
        label: "撤销最近删除",
        default_combo: "Ctrl+Z",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "toggle_fav_range",
        label: "切换全部 / 收藏范围",
        default_combo: "Ctrl+Q",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "new_group",
        label: "新建自定义分组",
        default_combo: "Ctrl+N",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "focus_search",
        label: "聚焦并全选搜索框",
        default_combo: "Ctrl+F",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "pin_window",
        label: "固定 / 取消固定面板窗口",
        default_combo: "Ctrl+P",
        scope: ShortcutScope::Panel,
        required: false,
    },
    ShortcutSpec {
        id: "open_shortcuts",
        label: "打开快捷键设置",
        default_combo: "Ctrl+K",
        scope: ShortcutScope::Panel,
        required: false,
    },
];

// 扩展项的 ID 同时决定 SQLite 键名，保持原 14 项的存储和顺序不变。
macro_rules! extended_shortcuts {
    ($(($id:literal, $label:literal, $default:literal)),+ $(,)?) => {
        pub const EXTENDED_SPECS: [ShortcutSpec; 14] = [
            $(ShortcutSpec {
                id: $id, label: $label, default_combo: $default,
                scope: ShortcutScope::Panel, required: false,
            }),+
        ];
        const EXTENDED_KEYS: [&str; 14] = [$(concat!("sc_", $id)),+];
    };
}

extended_shortcuts![
    ("quick_1", "快速粘贴第 1 条", "Ctrl+1"),
    ("quick_2", "快速粘贴第 2 条", "Ctrl+2"),
    ("quick_3", "快速粘贴第 3 条", "Ctrl+3"),
    ("quick_4", "快速粘贴第 4 条", "Ctrl+4"),
    ("quick_5", "快速粘贴第 5 条", "Ctrl+5"),
    ("quick_6", "快速粘贴第 6 条", "Ctrl+6"),
    ("quick_7", "快速粘贴第 7 条", "Ctrl+7"),
    ("quick_8", "快速粘贴第 8 条", "Ctrl+8"),
    ("quick_9", "快速粘贴第 9 条", "Ctrl+9"),
    ("quick_10", "快速粘贴第 10 条", "Ctrl+0"),
    ("category_all", "切换到全部类型", ""),
    ("category_text", "切换到文本", ""),
    ("category_image", "切换到图片", ""),
    ("category_files", "切换到文件", ""),
];

pub const QUICK_COUNT: usize = 10;

fn panel_specs() -> impl Iterator<Item = &'static ShortcutSpec> {
    PANEL_SPECS.iter().chain(&EXTENDED_SPECS)
}

pub fn quick_index(id: &str) -> Option<usize> {
    EXTENDED_SPECS[..QUICK_COUNT].iter().position(|spec| spec.id == id)
}

pub fn category_index(id: &str) -> Option<usize> {
    EXTENDED_SPECS[QUICK_COUNT..].iter().position(|spec| spec.id == id)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelShortcuts {
    pub paste_plain: String,
    pub copy_only: String,
    pub preview: String,
    pub toggle_pin: String,
    pub toggle_top_pin: String,
    pub edit_note: String,
    pub ext_action: String,
    pub delete_item: String,
    pub undo_delete: String,
    pub toggle_fav_range: String,
    pub new_group: String,
    pub focus_search: String,
    pub pin_window: String,
    pub open_shortcuts: String,
    pub extended: [String; EXTENDED_SPECS.len()],
}

impl Default for PanelShortcuts {
    fn default() -> Self {
        Self {
            paste_plain: "Ctrl+Enter".into(),
            copy_only: "Ctrl+C".into(),
            preview: "Space".into(),
            toggle_pin: "Ctrl+D".into(),
            toggle_top_pin: "Ctrl+T".into(),
            edit_note: "Ctrl+M".into(),
            ext_action: "Ctrl+O".into(),
            delete_item: "Delete".into(),
            undo_delete: "Ctrl+Z".into(),
            toggle_fav_range: "Ctrl+Q".into(),
            new_group: "Ctrl+N".into(),
            focus_search: "Ctrl+F".into(),
            pin_window: "Ctrl+P".into(),
            open_shortcuts: "Ctrl+K".into(),
            extended: EXTENDED_SPECS.map(|spec| spec.default_combo.to_owned()),
        }
    }
}

impl PanelShortcuts {
    pub fn quick_label(&self, index: usize) -> Option<&str> {
        self.extended[..QUICK_COUNT].get(index).map(String::as_str).filter(|s| !s.is_empty())
    }

    pub fn get(&self, id: &str) -> Option<&str> {
        Some(match id {
            "paste_plain" => &self.paste_plain,
            "copy_only" => &self.copy_only,
            "preview" => &self.preview,
            "toggle_pin" => &self.toggle_pin,
            "toggle_top_pin" => &self.toggle_top_pin,
            "edit_note" => &self.edit_note,
            "ext_action" => &self.ext_action,
            "delete_item" => &self.delete_item,
            "undo_delete" => &self.undo_delete,
            "toggle_fav_range" => &self.toggle_fav_range,
            "new_group" => &self.new_group,
            "focus_search" => &self.focus_search,
            "pin_window" => &self.pin_window,
            "open_shortcuts" => &self.open_shortcuts,
            _ => &self.extended[EXTENDED_SPECS.iter().position(|spec| spec.id == id)?],
        })
    }

    pub fn set(&mut self, id: &str, value: String) -> bool {
        match id {
            "paste_plain" => self.paste_plain = value,
            "copy_only" => self.copy_only = value,
            "preview" => self.preview = value,
            "toggle_pin" => self.toggle_pin = value,
            "toggle_top_pin" => self.toggle_top_pin = value,
            "edit_note" => self.edit_note = value,
            "ext_action" => self.ext_action = value,
            "delete_item" => self.delete_item = value,
            "undo_delete" => self.undo_delete = value,
            "toggle_fav_range" => self.toggle_fav_range = value,
            "new_group" => self.new_group = value,
            "focus_search" => self.focus_search = value,
            "pin_window" => self.pin_window = value,
            "open_shortcuts" => self.open_shortcuts = value,
            _ => {
                let Some(index) = EXTENDED_SPECS.iter().position(|spec| spec.id == id) else {
                    return false;
                };
                self.extended[index] = value;
            }
        }
        true
    }

    pub fn setting_pairs(&self) -> impl Iterator<Item = (&'static str, String)> {
        [
            ("sc_paste_plain", self.paste_plain.clone()),
            ("sc_copy_only", self.copy_only.clone()),
            ("sc_preview", self.preview.clone()),
            ("sc_toggle_pin", self.toggle_pin.clone()),
            ("sc_toggle_top_pin", self.toggle_top_pin.clone()),
            ("sc_edit_note", self.edit_note.clone()),
            ("sc_ext_action", self.ext_action.clone()),
            ("sc_delete_item", self.delete_item.clone()),
            ("sc_undo_delete", self.undo_delete.clone()),
            ("sc_toggle_fav_range", self.toggle_fav_range.clone()),
            ("sc_new_group", self.new_group.clone()),
            ("sc_focus_search", self.focus_search.clone()),
            ("sc_pin_window", self.pin_window.clone()),
            ("sc_open_shortcuts", self.open_shortcuts.clone()),
        ].into_iter().chain(EXTENDED_KEYS.into_iter().zip(self.extended.clone()))
    }

    pub fn load_setting_key(&mut self, key: &str, raw_val: &str) -> bool {
        let Some(id) = key.strip_prefix("sc_") else {
            return false;
        };
        let Some(spec) = find_spec(id) else {
            return false;
        };
        if raw_val.trim().is_empty() {
            return self.set(id, String::new());
        }
        if let Ok(combo) = parse_combo_for_target(raw_val, spec) {
            self.set(id, format_combo(combo.key, combo.modifiers))
        } else {
            // 若数据库中的自定义值损坏或非法，安全回退该项默认值
            self.set(id, spec.default_combo.to_string())
        }
    }
}

/// 供低级键盘钩子在非激活浮窗模式下无锁判断当前按键是否需要拦截转发给面板
const PANEL_COUNT: usize = PANEL_SPECS.len() + EXTENDED_SPECS.len();
static ACTIVE_PANEL_COMBOS: [AtomicU32; PANEL_COUNT] = [const { AtomicU32::new(0) }; PANEL_COUNT];

pub fn sync_active_panel_hooks(panel: &PanelShortcuts) {
    for (idx, spec) in panel_specs().enumerate() {
        let encoded = panel
            .get(spec.id)
            .filter(|s| !s.is_empty())
            .and_then(|s| parse_combo_raw(s).ok())
            .map(KeyCombo::encode)
            .unwrap_or(0);
        ACTIVE_PANEL_COMBOS[idx].store(encoded, Ordering::Relaxed);
    }
}

pub fn is_hook_panel_nav_key(vk: u32, ctrl: bool, shift: bool, alt: bool, win: bool) -> bool {
    if win || vk == 0 {
        return false;
    }
    let mods = (alt as u32) | ((ctrl as u32) << 1) | ((shift as u32) << 2);
    // 1. 系统固定导航与菜单快捷键
    if (mods == 0 && matches!(vk, 0x21..=0x24))
        || (mods == MOD_CTRL && matches!(vk, 0x47 | 0x48 | 0x4C))
        || (!(mods == MOD_CTRL && (0x30..=0x39).contains(&vk))
            && reserved_panel_conflict(KeyCombo { modifiers: mods, key: vk }).is_some()) {
        return true;
    }
    // 2. 兼容预览别名（预览绑定为 Space 时的 Ctrl+Space / Alt+P，以及删除绑定为 Delete 时的 Ctrl+Backspace）
    let preview_code = ACTIVE_PANEL_COMBOS[2].load(Ordering::Relaxed);
    if preview_code == (KeyCombo { modifiers: 0, key: 0x20 }.encode())
        && ((mods == MOD_CTRL && vk == 0x20) || (mods == MOD_ALT && vk == 0x50))
    {
        return true;
    }
    let delete_code = ACTIVE_PANEL_COMBOS[7].load(Ordering::Relaxed);
    if delete_code == (KeyCombo { modifiers: 0, key: 0x2E }.encode())
        && mods == MOD_CTRL
        && vk == 0x08
    {
        return true;
    }
    // 3. 未绑定或已改绑的数字键不再拦截，按当前 28 项键位匹配。
    let target = (KeyCombo { modifiers: mods, key: vk }).encode();
    ACTIVE_PANEL_COMBOS
        .iter()
        .any(|slot| slot.load(Ordering::Relaxed) == target)
}

pub fn find_spec(id: &str) -> Option<&'static ShortcutSpec> {
    GLOBAL_SPECS
        .iter()
        .chain(panel_specs())
        .find(|s| s.id == id)
}

pub fn key_name_to_vk(part: &str) -> Option<u32> {
    let up = part.trim().to_ascii_uppercase();
    match up.as_str() {
        "SPACE" => Some(0x20),
        "ENTER" | "RETURN" => Some(0x0D),
        "TAB" => Some(0x09),
        "ESC" | "ESCAPE" => Some(0x1B),
        "BACKSPACE" | "BS" => Some(0x08),
        "DELETE" | "DEL" => Some(0x2E),
        "INSERT" | "INS" => Some(0x2D),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        "LEFT" | "LEFTARROW" => Some(0x25),
        "UP" | "UPARROW" => Some(0x26),
        "RIGHT" | "RIGHTARROW" => Some(0x27),
        "DOWN" | "DOWNARROW" => Some(0x28),
        "MENU" | "APPS" => Some(0x5D),
        ";" | "SEMICOLON" => Some(0xBA),
        "=" | "PLUS" | "EQUAL" => Some(0xBB),
        "," | "COMMA" => Some(0xBC),
        "-" | "MINUS" => Some(0xBD),
        "." | "PERIOD" | "DOT" => Some(0xBE),
        "/" | "SLASH" => Some(0xBF),
        "`" | "~" | "BACKQUOTE" => Some(0xC0),
        "[" | "LBRACKET" => Some(0xDB),
        "\\" | "BACKSLASH" => Some(0xDC),
        "]" | "RBRACKET" => Some(0xDD),
        "'" | "QUOTE" => Some(0xDE),
        _ => {
            if let Some(f) = up
                .strip_prefix('F')
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|n| (1..=12).contains(n))
            {
                Some(0x6F + f)
            } else if up.len() == 1 && up.as_bytes()[0].is_ascii_alphanumeric() {
                Some(up.as_bytes()[0] as u32)
            } else {
                None
            }
        }
    }
}

pub fn vk_to_key_name(vk: u32) -> Option<String> {
    Some(match vk {
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x09 => "Tab".into(),
        0x1B => "Esc".into(),
        0x08 => "Backspace".into(),
        0x2E => "Delete".into(),
        0x2D => "Insert".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        0x5D => "Menu".into(),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(vk)?.to_string(),
        0xBA => ";".into(),
        0xBB => "=".into(),
        0xBC => ",".into(),
        0xBD => "-".into(),
        0xBE => ".".into(),
        0xBF => "/".into(),
        0xC0 => "`".into(),
        0xDB => "[".into(),
        0xDC => "\\".into(),
        0xDD => "]".into(),
        0xDE => "'".into(),
        _ => return None,
    })
}

pub fn format_combo(key: u32, modifiers: u32) -> String {
    let Some(key_name) = vk_to_key_name(key) else {
        return String::new();
    };
    let mut parts = Vec::with_capacity(5);
    for (bit, name) in [
        (MOD_CTRL, "Ctrl"),
        (MOD_ALT, "Alt"),
        (MOD_SHIFT, "Shift"),
        (MOD_WIN, "Win"),
    ] {
        if modifiers & bit != 0 {
            parts.push(name.to_string());
        }
    }
    parts.push(key_name);
    parts.join("+")
}

/// 将 UI 框架无关的按键名转换为主键 VK 码。
///
/// 支持 W3C/iced `keyboard::key::Named` 的 Debug 名（如 `Enter`、`ArrowUp`、`F5`、`Space`）
/// 以及单字符文本（字母数字与美式键盘符号）；修饰键与未知键统一返回 0。
pub fn key_event_to_vk(text: &str) -> u32 {
    if text == " " {
        return 0x20;
    }
    if text == "\r" || text == "\n" {
        return 0x0D;
    }
    let special: &[(&str, u32)] = &[
        ("Space", 0x20),
        ("Enter", 0x0D),
        ("Tab", 0x09),
        ("Escape", 0x1B),
        ("Backspace", 0x08),
        ("Delete", 0x2E),
        ("Insert", 0x2D),
        ("Home", 0x24),
        ("End", 0x23),
        ("PageUp", 0x21),
        ("PageDown", 0x22),
        ("ArrowLeft", 0x25),
        ("ArrowUp", 0x26),
        ("ArrowRight", 0x27),
        ("ArrowDown", 0x28),
        ("ContextMenu", 0x5D),
        ("F1", 0x70),
        ("F2", 0x71),
        ("F3", 0x72),
        ("F4", 0x73),
        ("F5", 0x74),
        ("F6", 0x75),
        ("F7", 0x76),
        ("F8", 0x77),
        ("F9", 0x78),
        ("F10", 0x79),
        ("F11", 0x7A),
        ("F12", 0x7B),
    ];
    if let Some(&(_, vk)) = special.iter().find(|(name, _)| *name == text) {
        return vk;
    }
    if text.len() == 1 {
        let b = text.as_bytes()[0];
        if b.is_ascii_alphanumeric() {
            return b.to_ascii_uppercase() as u32;
        }
        return match b {
            b'!' => b'1' as u32,
            b'@' => b'2' as u32,
            b'#' => b'3' as u32,
            b'$' => b'4' as u32,
            b'%' => b'5' as u32,
            b'^' => b'6' as u32,
            b'&' => b'7' as u32,
            b'*' => b'8' as u32,
            b'(' => b'9' as u32,
            b')' => b'0' as u32,
            b';' | b':' => 0xBA,
            b'=' | b'+' => 0xBB,
            b',' | b'<' => 0xBC,
            b'-' | b'_' => 0xBD,
            b'.' | b'>' => 0xBE,
            b'/' | b'?' => 0xBF,
            b'`' | b'~' => 0xC0,
            b'[' | b'{' => 0xDB,
            b'\\' | b'|' => 0xDC,
            b']' | b'}' => 0xDD,
            b'\'' | b'"' => 0xDE,
            _ => 0,
        };
    }
    0
}

pub fn parse_combo_raw(raw: &str) -> Result<KeyCombo, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("快捷键不能为空".into());
    }
    let mut modifiers = 0u32;
    let mut key = None;
    for part in trimmed.split('+') {
        let token = part.trim();
        if token.is_empty() {
            return Err("快捷键格式无效".into());
        }
        let modifier = match token.to_ascii_uppercase().as_str() {
            "ALT" => MOD_ALT,
            "CTRL" | "CONTROL" => MOD_CTRL,
            "SHIFT" => MOD_SHIFT,
            "WIN" | "META" | "SUPER" => MOD_WIN,
            _ => 0,
        };
        if modifier != 0 {
            if modifiers & modifier != 0 {
                return Err("热键修饰键重复".into());
            }
            modifiers |= modifier;
            continue;
        }
        let vk = key_name_to_vk(token).ok_or_else(|| "不支持的按键".to_string())?;
        if key.replace(vk).is_some() {
            return Err("热键只能包含一个主键".into());
        }
    }
    let key = key.ok_or_else(|| "请按下有效主键（字母、数字、功能键或常用符号）".to_string())?;
    Ok(KeyCombo { modifiers, key })
}

pub fn parse_combo_for_scope(raw: &str, scope: ShortcutScope) -> Result<KeyCombo, String> {
    let combo = parse_combo_raw(raw)?;
    // 先检查全局 Shift 组合，让 Shift+Tab 等面板保留键也给出输入保护提示。
    if scope == ShortcutScope::Global
        && combo.modifiers == MOD_SHIFT
        && !(0x70..=0x7B).contains(&combo.key)
    {
        return Err("全局热键不能单独使用 Shift 搭配字符或编辑导航键（会影响大写输入与文本选择），请搭配 Ctrl / Alt / Win 或使用 Shift+F1–F12".into());
    }
    if combo.key == 0x1B {
        return Err("Esc 为系统固定返回/取消键，不可自定义绑定".into());
    }
    if let Some(reserved_desc) = reserved_panel_conflict(combo) {
        return Err(format!(
            "快捷键冲突：「{}」为系统保留键位（{}）",
            format_combo(combo.key, combo.modifiers),
            reserved_desc
        ));
    }
    match scope {
        ShortcutScope::Global => {
            if combo.modifiers == MOD_CTRL
                && matches!(combo.key, 0x41 | 0x43 | 0x56 | 0x58 | 0x59 | 0x5A)
            {
                return Err("全局热键不能占用系统标准剪贴板与编辑快捷键（Ctrl+C/V/X/A/Z/Y），请搭配 Alt / Shift / Win".into());
            }
            if matches!(combo.modifiers, MOD_CTRL | MOD_CTRL_SHIFT)
                && matches!(combo.key, 0x08 | 0x23..=0x28 | 0x2D | 0x2E)
            {
                return Err("全局热键不能占用系统标准文本导航、选区与编辑组合键，请搭配 Alt / Win 或换用其他键位".into());
            }
            if combo.modifiers == 0 && !(0x70..=0x7B).contains(&combo.key) {
                return Err("全局热键除 F1–F12 外必须搭配 Ctrl / Alt / Shift / Win 修饰键".into());
            }
        }
        ShortcutScope::Panel => {
            if combo.modifiers & MOD_WIN != 0 {
                return Err("面板内快捷键不支持 Win 键，请使用 Ctrl / Alt / Shift 组合".into());
            }
            let is_non_typing_single = matches!(
                combo.key,
                0x20 | 0x2E | 0x2D | 0x24 | 0x23 | 0x21 | 0x22 | 0x70..=0x7B
            );
            let has_ctrl_or_alt = (combo.modifiers & (MOD_CTRL | MOD_ALT)) != 0;
            if !has_ctrl_or_alt {
                let shift_allowed = matches!(
                    combo.key,
                    0x0D | 0x2E | 0x2D | 0x24 | 0x23 | 0x21 | 0x22 | 0x70..=0x7B
                );
                if combo.modifiers == 0 && !is_non_typing_single {
                    return Err("字母、数字与符号在面板内必须搭配 Ctrl 或 Alt，以免影响搜索输入".into());
                }
                if combo.modifiers == MOD_SHIFT && !shift_allowed {
                    return Err("Shift 搭配字符键会影响搜索框大写输入，请搭配 Ctrl 或 Alt".into());
                }
            }
        }
    }
    Ok(combo)
}

fn own_quick_key(id: &str, combo: KeyCombo) -> bool {
    combo.modifiers == MOD_CTRL && (0x30..=0x39).contains(&combo.key)
        && quick_index(id) == Some(((combo.key - 0x30 + 9) % 10) as usize)
}

/// Ctrl+数字仅允许还原该槽位自身的默认值，其他作用域仍遵守保留键校验。
pub fn parse_combo_for_target(raw: &str, spec: &ShortcutSpec) -> Result<KeyCombo, String> {
    if spec.scope == ShortcutScope::Panel && spec.id.starts_with("quick_") {
        let combo = parse_combo_raw(raw)?;
        if own_quick_key(spec.id, combo) {
            return Ok(combo);
        }
    }
    parse_combo_for_scope(raw, spec.scope)
}

pub fn reserved_panel_conflict(combo: KeyCombo) -> Option<&'static str> {
    match (combo.modifiers, combo.key) {
        (0, 0x1B) => Some("关闭弹条 / 详情 / 收起面板"),
        (0, 0x0D) => Some("粘贴当前选中记录"),
        (0, 0x26) | (0, 0x28) => Some("上下移动选中记录"),
        (0, 0x25) | (0, 0x27) => Some("切换文本 / 图片 / 文件分类"),
        (0, 0x09) | (MOD_SHIFT, 0x09) => Some("切换自定义分组"),
        (0, 0x5D) | (MOD_SHIFT, 0x79) => Some("打开记录右键菜单"),
        (MOD_CTRL, 0xBC) => Some("打开或关闭偏好设置"),
        (MOD_CTRL, 0x30..=0x39) => Some("快速粘贴第 1~10 条记录"),
        _ => None,
    }
}

/// 判断录制态下的按键是否表示“清空该可选快捷键”
pub fn is_recording_clear_key(target_id: &str, vk: u32, modifiers: u32) -> bool {
    let Some(spec) = find_spec(target_id) else {
        return false;
    };
    if spec.required || modifiers != 0 {
        return false;
    }
    if vk == 0x08 {
        return true;
    }
    // 单键 Delete 对「删除当前记录」动作为合法绑定值，其余可选动作按单键 Delete 直接清空
    vk == 0x2E && target_id != "delete_item"
}

/// 加载或升级配置后对全局与面板快捷键执行统一跨作用域冲突清洗：
/// 保留合法全局热键优先级（wake > settings > pause），自动清空与之重复或命中系统保留键的冲突面板绑定
pub fn sanitize_loaded_shortcuts(
    wake_hotkey: &mut String,
    settings_hotkey: &mut String,
    pause_hotkey: &mut String,
    panel: &mut PanelShortcuts,
) {
    let wake_combo = parse_combo_for_scope(wake_hotkey, ShortcutScope::Global)
        .ok()
        .filter(|c| reserved_panel_conflict(*c).is_none())
        .unwrap_or_else(|| parse_combo_raw("Win+V").unwrap());
    *wake_hotkey = format_combo(wake_combo.key, wake_combo.modifiers);

    let mut used = vec![wake_combo];

    let settings_combo = (!settings_hotkey.trim().is_empty())
        .then(|| parse_combo_for_scope(settings_hotkey, ShortcutScope::Global).ok())
        .flatten()
        .filter(|c| reserved_panel_conflict(*c).is_none() && !used.contains(c));
    match settings_combo {
        Some(c) => {
            *settings_hotkey = format_combo(c.key, c.modifiers);
            used.push(c);
        }
        None => settings_hotkey.clear(),
    }

    let pause_combo = (!pause_hotkey.trim().is_empty())
        .then(|| parse_combo_for_scope(pause_hotkey, ShortcutScope::Global).ok())
        .flatten()
        .filter(|c| reserved_panel_conflict(*c).is_none() && !used.contains(c));
    match pause_combo {
        Some(c) => {
            *pause_hotkey = format_combo(c.key, c.modifiers);
            used.push(c);
        }
        None => pause_hotkey.clear(),
    }

    for spec in panel_specs() {
        let cur = panel.get(spec.id).unwrap_or("").trim().to_string();
        if cur.is_empty() {
            continue;
        }
        let valid = parse_combo_for_target(&cur, spec)
            .ok()
            .filter(|c| !used.contains(c));
        match valid {
            Some(c) => {
                let _ = panel.set(spec.id, format_combo(c.key, c.modifiers));
                used.push(c);
            }
            None => {
                let _ = panel.set(spec.id, String::new());
            }
        }
    }
}

/// 跨全局与面板全量检测冲突，返回冲突项的中文功能名
pub fn check_conflict(
    target_id: &str,
    candidate: KeyCombo,
    wake_hotkey: &str,
    settings_hotkey: &str,
    pause_hotkey: &str,
    panel: &PanelShortcuts,
) -> Result<(), String> {
    if find_spec(target_id).is_none() {
        return Err("未知快捷键配置项".into());
    }
    if let Some(reserved_desc) = reserved_panel_conflict(candidate).filter(|_| !own_quick_key(target_id, candidate)) {
        return Err(format!(
            "快捷键冲突：「{}」为系统保留键位（{}）",
            format_combo(candidate.key, candidate.modifiers),
            reserved_desc
        ));
    }
    let globals = [
        ("wake", "呼出 / 收起面板", wake_hotkey),
        ("settings", "打开偏好设置", settings_hotkey),
        ("pause_capture", "全局暂停 / 恢复监听", pause_hotkey),
    ];
    for (id, label, raw) in globals {
        if id == target_id || raw.trim().is_empty() {
            continue;
        }
        if let Ok(existing) = parse_combo_raw(raw) {
            if existing == candidate {
                return Err(format!(
                    "快捷键冲突：「{}」已分配给「{}」",
                    format_combo(candidate.key, candidate.modifiers),
                    label
                ));
            }
        }
    }
    for p_spec in panel_specs() {
        if p_spec.id == target_id {
            continue;
        }
        if let Some(raw) = panel.get(p_spec.id) {
            if !raw.trim().is_empty() {
                if let Ok(existing) = parse_combo_raw(raw) {
                    if existing == candidate {
                        return Err(format!(
                            "快捷键冲突：「{}」已分配给「{}」",
                            format_combo(candidate.key, candidate.modifiers),
                            p_spec.label
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn is_typing_key_without_ctrl_alt(combo: KeyCombo) -> bool {
    (combo.modifiers & (MOD_CTRL | MOD_ALT)) == 0
        && matches!(
            combo.key,
            0x20 | 0x08 | 0x2E | 0x2D | 0x24 | 0x23 | 0x30..=0x39 | 0x41..=0x5A | 0xBA..=0xDE
        )
}

fn is_search_input_protected_combo(
    pressed: KeyCombo,
    search_empty: bool,
    _search_pending: bool,
) -> bool {
    match (pressed.modifiers, pressed.key) {
        // 搜索框为空时，Ctrl+C 和左右方向键仍可操作面板。
        (MOD_CTRL, 0x43) | (0, 0x25 | 0x27) => !search_empty,
        // 防抖期间也只编辑搜索文本，不能删除历史记录。
        (MOD_CTRL, 0x41 | 0x58 | 0x56 | 0x5A | 0x59)
        | (0 | MOD_SHIFT | MOD_CTRL | MOD_CTRL_SHIFT, 0x08 | 0x23 | 0x24 | 0x2E)
        | (MOD_SHIFT | MOD_CTRL | MOD_CTRL_SHIFT, 0x25 | 0x27)
        | (0 | MOD_SHIFT | MOD_CTRL, 0x2D) => true,
        _ => is_typing_key_without_ctrl_alt(pressed),
    }
}

/// 根据当前按键与面板状态解析命中的面板动作 ID（未命中返回 `""`）
#[allow(clippy::too_many_arguments)]
pub fn resolve_panel_action(
    vk: u32,
    ctrl: bool,
    shift: bool,
    alt: bool,
    editing_search: bool,
    search_empty: bool,
    search_pending: bool,
    preview_open: bool,
    panel: &PanelShortcuts,
) -> &'static str {
    if vk == 0 {
        return "";
    }
    let mods = (alt as u32) | ((ctrl as u32) << 1) | ((shift as u32) << 2);
    let pressed = KeyCombo {
        modifiers: mods,
        key: vk,
    };

    if editing_search && is_search_input_protected_combo(pressed, search_empty, search_pending) {
        return "";
    }

    // 预览详情页开启时允许响应的动作集合
    const PREVIEW_ALLOWED: &[&str] = &[
        "pin_window",
        "open_shortcuts",
        "ext_action",
        "toggle_pin",
        "toggle_top_pin",
        "edit_note",
        "preview",
        "paste_plain",
        "copy_only",
    ];

    let is_allowed = |id: &str| !preview_open || PREVIEW_ALLOWED.contains(&id) || quick_index(id).is_some();

    // 显式绑定始终优先于历史兼容别名。
    for spec in panel_specs() {
        let Some(raw) = panel.get(spec.id).filter(|s| !s.is_empty()) else {
            continue;
        };
        if parse_combo_raw(raw).ok() == Some(pressed) {
            return if is_allowed(spec.id) { spec.id } else { "" };
        }
    }

    // 第二优先级：未与任何显式绑定冲突时的历史兼容别名
    if is_allowed("preview")
        && panel
            .get("preview")
            .and_then(|r| parse_combo_raw(r).ok())
            == Some(KeyCombo {
                modifiers: 0,
                key: 0x20,
            })
        && ((mods == MOD_CTRL && vk == 0x20) || (mods == MOD_ALT && vk == 0x50))
    {
        return "preview";
    }
    if is_allowed("delete_item")
        && panel
            .get("delete_item")
            .and_then(|r| parse_combo_raw(r).ok())
            == Some(KeyCombo {
                modifiers: 0,
                key: 0x2E,
            })
        && mods == MOD_CTRL
        && vk == 0x08
    {
        return "delete_item";
    }

    ""
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_keys_round_trip_without_relaxing_reserved_shortcuts() {
        let mut panel = PanelShortcuts::default();
        assert_eq!(GLOBAL_SPECS.len() + panel_specs().count(), 31);
        for i in 0..QUICK_COUNT {
            let expected = format!("Ctrl+{}", (i + 1) % 10);
            assert_eq!(panel.quick_label(i), Some(expected.as_str()));
            let key = parse_combo_raw(&expected).unwrap();
            let id = resolve_panel_action(key.key, true, false, false, false, true, false, false, &panel);
            assert_eq!(quick_index(id), Some(i));
            assert!(check_conflict(id, key, "Win+V", "Alt+X", "", &panel).is_ok());
            assert!(check_conflict("category_all", key, "Win+V", "Alt+X", "", &panel).is_err());
            assert!(parse_combo_for_scope(&expected, ShortcutScope::Panel).is_err());
            assert!(parse_combo_for_scope(&expected, ShortcutScope::Global).is_err());
        }
        assert_eq!(panel.quick_label(10), None);
        panel.set("quick_2", "Alt+F2".into());
        panel.set("quick_10", String::new());
        for (index, spec) in EXTENDED_SPECS[QUICK_COUNT..].iter().enumerate() {
            assert_eq!(panel.get(spec.id), Some(""));
            panel.set(spec.id, format!("Alt+{}", index + 1));
            let id = resolve_panel_action(0x31 + index as u32, false, false, true, false, true, false, false, &panel);
            assert_eq!(category_index(id), Some(index));
        }
        let mut saved = PanelShortcuts::default();
        for (key, value) in panel.setting_pairs() {
            assert!(saved.load_setting_key(key, &value), "{key}");
        }
        sanitize_loaded_shortcuts(&mut "Win+V".into(), &mut "Alt+X".into(), &mut String::new(), &mut saved);
        assert_eq!(saved, panel);
        assert_eq!(saved.quick_label(9), None);
        assert_eq!(saved.quick_label(1), Some("Alt+F2"));
    }

    #[test]
    fn parse_and_format_extended_keys_and_scope_rules() {
        for raw in [
            "Win+V",
            "Alt+X",
            "Ctrl+Shift+P",
            "F9",
            "Ctrl+;",
            "Alt+`",
            "Ctrl+PageDown",
        ] {
            let c = parse_combo_for_scope(raw, ShortcutScope::Global).unwrap();
            let formatted = format_combo(c.key, c.modifiers);
            assert_eq!(parse_combo_raw(&formatted).unwrap(), c);
        }
        // 全局热键拒绝无修饰字母、单键 Delete、Esc 及系统保留导航键（如 Ctrl+1 / Ctrl+, / Shift+F10）
        for bad in ["V", "Delete", "Space", "Esc", "Ctrl+Esc", "Ctrl+1", "Ctrl+,", "Shift+F10"] {
            assert!(parse_combo_for_scope(bad, ShortcutScope::Global).is_err(), "{bad}");
        }
        // 面板快捷键支持 Space / Delete / F2 / Ctrl+Enter，拒绝 Win 组合、无修饰字母及系统保留键
        for ok in ["Space", "Delete", "F2", "Ctrl+Enter", "Alt+C", "Ctrl+Shift+D", "Shift+Delete"] {
            assert!(parse_combo_for_scope(ok, ShortcutScope::Panel).is_ok(), "{ok}");
        }
        for bad in ["Win+C", "C", "Shift+C", "Enter", "Esc", "Up", "Tab", "Ctrl+1", "Ctrl+,"] {
            assert!(parse_combo_for_scope(bad, ShortcutScope::Panel).is_err(), "{bad}");
        }
    }

    fn assert_global_rejected_and_cleared(raw: &str, reason: &str) {
        let err = parse_combo_for_scope(raw, ShortcutScope::Global).unwrap_err();
        assert!(err.contains(reason), "{raw}: {err}");
        let mut wake = raw.to_string();
        let mut settings = raw.to_string();
        let mut pause = raw.to_string();
        let mut panel = PanelShortcuts::default();
        sanitize_loaded_shortcuts(&mut wake, &mut settings, &mut pause, &mut panel);
        assert_eq!(wake, "Win+V", "{raw}");
        assert!(settings.is_empty() && pause.is_empty(), "{raw}");
        assert_eq!(panel.copy_only, "Ctrl+C");
    }

    #[test]
    fn global_hotkeys_preserve_standard_edit_shortcuts_on_load() {
        for raw in ["Ctrl+V", "Ctrl+C", "Ctrl+X", "Ctrl+A", "Ctrl+Z", "Ctrl+Y"] {
            assert_global_rejected_and_cleared(raw, "系统标准剪贴板与编辑快捷键");
        }
        assert!(parse_combo_for_scope("Ctrl+C", ShortcutScope::Panel).is_ok());
    }

    #[test]
    fn global_hotkeys_preserve_typing_and_text_navigation() {
        for key in [
            "A", "1", ";", "Space", "Enter", "Tab", "PageUp", "PageDown",
            "Left", "Right", "Up", "Down", "Home", "End", "Insert", "Delete", "Backspace",
        ] {
            assert_global_rejected_and_cleared(&format!("Shift+{key}"), "不能单独使用 Shift");
        }
        for key in ["Left", "Right", "Up", "Down", "Home", "End", "Backspace", "Delete", "Insert"] {
            for modifier in ["Ctrl", "Ctrl+Shift"] {
                assert_global_rejected_and_cleared(&format!("{modifier}+{key}"), "标准文本导航");
            }
        }
        for raw in [
            "Shift+F1", "Shift+F9", "Shift+F12", "F9", "Ctrl+Shift+V", "Ctrl+Alt+V",
            "Ctrl+Alt+Left", "Win+V", "Alt+X", "Alt+C", "Ctrl+Alt+S", "Ctrl+Enter", "Ctrl+Space",
        ] {
            assert!(parse_combo_for_scope(raw, ShortcutScope::Global).is_ok(), "{raw}");
        }
        for raw in ["Shift+Delete", "Ctrl+Left", "Ctrl+Shift+Home", "Ctrl+Backspace"] {
            assert!(parse_combo_for_scope(raw, ShortcutScope::Panel).is_ok(), "{raw}");
        }
    }

    #[test]
    fn conflict_detection_blocks_duplicate_across_global_and_panel() {
        let panel = PanelShortcuts::default();
        let dup_global = parse_combo_for_scope("Alt+X", ShortcutScope::Panel).unwrap();
        assert!(check_conflict("copy_only", dup_global, "Win+V", "Alt+X", "", &panel)
            .unwrap_err()
            .contains("打开偏好设置"));

        let dup_panel = parse_combo_for_scope("Ctrl+D", ShortcutScope::Panel).unwrap();
        assert!(check_conflict("copy_only", dup_panel, "Win+V", "Alt+X", "", &panel)
            .unwrap_err()
            .contains("加入 / 取消收藏"));

        // 自身原键位不视为冲突
        let same = parse_combo_for_scope("Ctrl+C", ShortcutScope::Panel).unwrap();
        assert!(check_conflict("copy_only", same, "Win+V", "Alt+X", "", &panel).is_ok());
    }

    #[test]
    fn recording_clear_semantics_preserve_delete_binding_for_delete_action() {
        assert!(!is_recording_clear_key("wake", 0x08, 0));
        assert!(is_recording_clear_key("settings", 0x08, 0));
        assert!(is_recording_clear_key("pause_capture", 0x2E, 0));
        assert!(is_recording_clear_key("copy_only", 0x2E, 0));
        // 删除记录动作按单键 Delete 为绑定，按单键 Backspace 为清空
        assert!(!is_recording_clear_key("delete_item", 0x2E, 0));
        assert!(is_recording_clear_key("delete_item", 0x08, 0));
    }

    #[test]
    fn resolve_panel_action_respects_search_focus_and_custom_bindings() {
        let mut panel = PanelShortcuts::default();
        // 搜索框聚焦且非空时，Space 与 Ctrl+C 让位给文本输入，Ctrl+Space 仍可触发预览
        assert_eq!(
            resolve_panel_action(0x20, false, false, false, true, false, false, false, &panel),
            ""
        );
        assert_eq!(
            resolve_panel_action(0x20, true, false, false, true, false, false, false, &panel),
            "preview"
        );
        assert_eq!(
            resolve_panel_action(0x43, true, false, false, true, false, false, false, &panel),
            ""
        );
        assert_eq!(
            resolve_panel_action(0x43, true, false, false, true, false, true, false, &panel),
            ""
        );
        assert_eq!(
            resolve_panel_action(0x43, true, false, false, false, false, true, false, &panel),
            "copy_only"
        );
        // 自定义改键为 Alt+C 后，无论搜索框是否非空均可触发复制，且钩子快照即时同步
        panel.set("copy_only", "Alt+C".into());
        sync_active_panel_hooks(&panel);
        assert!(is_hook_panel_nav_key(0x43, false, false, true, false));
        assert!(is_hook_panel_nav_key(0x31, true, false, false, false));
        panel.set("quick_1", "Alt+F3".into());
        panel.set("quick_10", String::new());
        panel.set("category_image", "Ctrl+Shift+I".into());
        sync_active_panel_hooks(&panel);
        assert!(!is_hook_panel_nav_key(0x31, true, false, false, false));
        assert!(!is_hook_panel_nav_key(0x30, true, false, false, false));
        assert!(is_hook_panel_nav_key(0x72, false, false, true, false));
        assert!(is_hook_panel_nav_key(0x49, true, true, false, false));
        assert_eq!(resolve_panel_action(0x72, false, false, true, false, true, false, false, &panel), "quick_1");
        assert_eq!(resolve_panel_action(0x31, true, false, false, false, true, false, false, &panel), "");
        sync_active_panel_hooks(&PanelShortcuts::default());
        assert_eq!(
            resolve_panel_action(0x43, false, false, true, true, false, false, false, &panel),
            "copy_only"
        );
    }

    #[test]
    fn search_navigation_and_selection_never_trigger_custom_delete() {
        let mut panel = PanelShortcuts::default();
        for (binding, vk, ctrl, shift) in [
            ("Ctrl+Shift+Home", 0x24, true, true),
            ("Ctrl+Shift+End", 0x23, true, true),
            ("Shift+Left", 0x25, false, true),
            ("Shift+Right", 0x27, false, true),
            ("Ctrl+Left", 0x25, true, false),
            ("Ctrl+Right", 0x27, true, false),
            ("Ctrl+Shift+Left", 0x25, true, true),
            ("Ctrl+Shift+Right", 0x27, true, true),
            ("Ctrl+Shift+Delete", 0x2E, true, true),
            ("Ctrl+Shift+Backspace", 0x08, true, true),
        ] {
            assert!(panel.set("delete_item", binding.into()));
            for empty in [false, true] {
                for pending in [false, true] {
                    let resolve = |editing| {
                        resolve_panel_action(
                            vk, ctrl, shift, false, editing, empty, pending, false, &panel,
                        )
                    };
                    assert_eq!(
                        resolve(true), "", "{binding}, empty={empty}, pending={pending}"
                    );
                    assert_eq!(resolve(false), "delete_item", "{binding}");
                }
            }
        }
    }

    #[test]
    fn search_protects_delete_and_ctrl_backspace_even_while_pending() {
        let mut panel = PanelShortcuts::default();
        for (binding, vk, ctrl) in [
            ("Delete", 0x2E, false),
            ("Delete", 0x08, true),
            ("Ctrl+Backspace", 0x08, true),
        ] {
            assert!(panel.set("delete_item", binding.into()));
            for empty in [false, true] {
                for pending in [false, true] {
                    let resolve = |editing| {
                        resolve_panel_action(
                            vk, ctrl, false, false, editing, empty, pending, false, &panel,
                        )
                    };
                    assert_eq!(resolve(true), "", "{binding}, empty={empty}, pending={pending}");
                    assert_eq!(resolve(false), "delete_item", "{binding}");
                }
            }
        }
    }

    #[test]
    fn key_event_mapping_covers_named_keys_and_symbols() {
        assert_eq!(key_event_to_vk("Enter"), 0x0D);
        assert_eq!(key_event_to_vk("Tab"), 0x09);
        assert_eq!(key_event_to_vk("Escape"), 0x1B);
        assert_eq!(key_event_to_vk("Backspace"), 0x08);
        assert_eq!(key_event_to_vk("Delete"), 0x2E);
        assert_eq!(key_event_to_vk("ArrowUp"), 0x26);
        assert_eq!(key_event_to_vk("F5"), 0x74);
        assert_eq!(key_event_to_vk(" "), 0x20);
        assert_eq!(key_event_to_vk("c"), 0x43);
        assert_eq!(key_event_to_vk(","), 0xBC);
        assert_eq!(key_event_to_vk("!"), 0x31);
        assert_eq!(key_event_to_vk(")"), 0x30);
        // 修饰键必须始终映射为 0，绝不可误匹配为字母键触发快捷键
        for modifier in ["Shift", "Control", "Alt", "AltGraph", "Super", "Meta", "CapsLock", "\u{0010}"] {
            assert_eq!(key_event_to_vk(modifier), 0);
        }
        // 显式绑定 Alt+P 应覆盖默认 Space 预览的 Alt+P 兼容别名；且将删除改为 Ctrl+C 后搜索框非空按 Ctrl+C 绝不误删
        let mut custom = PanelShortcuts::default();
        custom.set("toggle_pin", "Alt+P".into());
        assert_eq!(
            resolve_panel_action(0x50, false, false, true, false, true, false, false, &custom),
            "toggle_pin"
        );
        custom.set("copy_only", "".into());
        custom.set("delete_item", "Ctrl+C".into());
        assert_eq!(
            resolve_panel_action(0x43, true, false, false, true, false, false, false, &custom),
            ""
        );
        // 即使在 60ms 防抖待刷新窗口内（search_pending = true），非空搜索框按 Ctrl+C 也绝不触发重映射删除
        assert_eq!(
            resolve_panel_action(0x43, true, false, false, true, false, true, false, &custom),
            ""
        );

        // P1-05: 历史升级若全局唤醒键已配置为 Ctrl+D，加载清洗必须保留全局 Ctrl+D 并自动清空冲突的默认面板收藏键
        let mut wake = "Ctrl+D".to_string();
        let mut set_hk = "Alt+X".to_string();
        let mut pause_hk = "Alt+X".to_string();
        let mut upgraded_panel = PanelShortcuts::default();
        sanitize_loaded_shortcuts(&mut wake, &mut set_hk, &mut pause_hk, &mut upgraded_panel);
        assert_eq!(wake, "Ctrl+D");
        assert_eq!(set_hk, "Alt+X");
        assert_eq!(pause_hk, "");
        assert_eq!(upgraded_panel.toggle_pin, "");
    }
}
