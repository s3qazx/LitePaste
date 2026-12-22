//! 独立偏好设置窗。各分区只构造当前可见的组件。
use crate::{
    preferences::{Field, Job, Pending, PrefsMsg as P, Setting as S, Tab, Transfer},
    skin::{accent_icon, icon, palette, status_color},
    widgets::keycap,
    App, Msg, Page,
};
use iced::widget::{
    button, column, container, image, row, scrollable, space, text, text_input, toggler, Column,
    TextInput,
};
use iced::{border, color, Center, Color, Element, Fill, Font};
use litepaste_core::{
    shortcuts::{ShortcutSpec, EXTENDED_SPECS, GLOBAL_SPECS, PANEL_SPECS},
    win_hooks,
};
use std::sync::OnceLock;

fn brand(size: f32) -> Element<'static, Msg> {
    static HANDLE: OnceLock<image::Handle> = OnceLock::new();
    let icon = HANDLE.get_or_init(|| {
        image::Handle::from_rgba(
            96,
            96,
            litepaste_core::icon::generate_app_icon_rgba_sized(96),
        )
    });
    image(icon.clone()).width(size).height(size).into()
}

fn muted<'a>(value: &'a str) -> Element<'a, Msg> {
    text(value)
        .size(13)
        .style(|theme| text::Style {
            color: Some(palette(theme).muted),
        })
        .into()
}

fn heading(value: &'static str) -> Element<'static, Msg> {
    text(value)
        .size(13)
        .style(|theme| text::Style {
            color: Some(palette(theme).muted),
        })
        .into()
}

fn group<'a>(children: Column<'a, Msg>) -> Element<'a, Msg> {
    container(children.spacing(6))
        .width(Fill)
        .padding([10, 16])
        .style(|theme| {
            let p = palette(theme);
            container::Style {
                background: Some(p.surface.into()),
                text_color: Some(p.text),
                border: border::rounded(12).width(1).color(p.subtle),
                shadow: p.shadow(0),
                ..Default::default()
            }
        })
        .into()
}

fn field<'a>(
    title: &'static str,
    hint: &'a str,
    control: impl Into<Element<'a, Msg>>,
) -> Element<'a, Msg> {
    let mut labels = column![text(title).size(14)].spacing(4).width(Fill);
    if !hint.is_empty() {
        labels = labels.push(muted(hint));
    }
    row![labels]
        .push(control)
        .align_y(Center)
        .spacing(14)
        .padding([6, 0])
        .into()
}

fn line() -> Element<'static, Msg> {
    container(space())
        .width(Fill)
        .height(1)
        .style(|theme| container::Style {
            background: Some(palette(theme).subtle.into()),
            ..Default::default()
        })
        .into()
}

fn switch_style(theme: &iced::Theme, status: toggler::Status) -> toggler::Style {
    let p = palette(theme);
    let on = matches!(
        status,
        toggler::Status::Active { is_toggled: true }
            | toggler::Status::Hovered { is_toggled: true }
    );
    let hover = matches!(status, toggler::Status::Hovered { .. });
    toggler::Style {
        background: if on {
            p.accent
        } else if hover {
            p.muted
        } else {
            p.line
        }
        .into(),
        foreground: Color::WHITE.into(),
        ..toggler::default(theme, status)
    }
}

fn switch(value: bool, change: fn(bool) -> S) -> Element<'static, Msg> {
    toggler(value)
        .size(19)
        .on_toggle(move |next| Msg::Prefs(P::Set(change(next))))
        .style(switch_style)
        .into()
}

fn choice(
    current: &str,
    options: &[(&'static str, &'static str)],
    change: fn(&'static str) -> S,
) -> Element<'static, Msg> {
    let mut controls = row![].spacing(2);
    for &(value, label) in options {
        let selected = value == current;
        controls = controls.push(
            button(text(label).size(13))
                .padding([5, 9])
                .on_press(Msg::Prefs(P::Set(change(value))))
                .style(move |theme, status| {
                    let p = palette(theme);
                    let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
                    button::Style {
                        background: (selected || hover)
                            .then_some(if selected { p.surface } else { p.hover }.into()),
                        text_color: if selected { p.blue() } else { p.muted },
                        border: border::rounded(6),
                        shadow: if selected {
                            p.shadow(0)
                        } else {
                            Default::default()
                        },
                        ..Default::default()
                    }
                }),
        );
    }
    container(controls)
        .padding(3)
        .style(|theme| container::Style {
            background: Some(palette(theme).bg.into()),
            border: border::rounded(8),
            ..Default::default()
        })
        .into()
}

fn input(field: Field, value: &str, placeholder: &str) -> TextInput<'static, Msg> {
    text_input(placeholder, value)
        .padding([8, 10])
        .size(13)
        .on_input(move |v| Msg::Prefs(P::Edit(field, v)))
        .style(|theme, status| {
            let p = palette(theme);
            let active = matches!(status, text_input::Status::Focused { .. });
            text_input::Style {
                background: p.bg.into(),
                value: p.text,
                placeholder: p.muted,
                border: border::rounded(7)
                    .width(1)
                    .color(if active { p.accent } else { p.line }),
                selection: p.accent.scale_alpha(0.32),
                icon: p.muted,
            }
        })
}

#[derive(Clone, Copy)]
enum Tone {
    Default,
    Primary,
    Danger,
}

fn action(label: &'static str, msg: Msg, tone: Tone) -> Element<'static, Msg> {
    button(text(label).size(13))
        .padding([7, 11])
        .on_press(msg)
        .style(move |theme, status| {
            let p = palette(theme);
            let active = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let mut style = button::Style {
                border: border::rounded(7),
                ..Default::default()
            };
            match tone {
                Tone::Default => {
                    style.text_color = if active { p.blue() } else { p.text };
                    style.background = Some(if active { p.soft } else { p.surface }.into());
                    style.border =
                        style
                            .border
                            .width(1)
                            .color(if active { p.accent } else { p.line });
                }
                Tone::Danger => {
                    let red = p.danger();
                    style.text_color = red;
                    style.background =
                        Some(red.scale_alpha(if active { 0.18 } else { 0.08 }).into());
                }
                Tone::Primary => {
                    style.text_color = Color::WHITE;
                    style.background = Some(
                        if active {
                            color!(0x1D4ED8)
                        } else {
                            color!(0x2563EB)
                        }
                        .into(),
                    );
                }
            }
            style
        })
        .into()
}

fn btn(label: &'static str, value: P) -> Element<'static, Msg> {
    action(label, Msg::Prefs(value), Tone::Default)
}
fn run(label: &'static str, job: Job) -> Element<'static, Msg> {
    btn(label, P::Run(job))
}
fn primary(label: &'static str, value: P) -> Element<'static, Msg> {
    action(label, Msg::Prefs(value), Tone::Primary)
}
fn danger(label: &'static str, value: P) -> Element<'static, Msg> {
    action(label, Msg::Prefs(value), Tone::Danger)
}

impl App {
    pub fn preferences_view(&self) -> Element<'_, Msg> {
        let p = &self.prefs;
        let mode = if self.demo {
            "演示模式"
        } else {
            p.system.mode
        };
        let mut sidebar = column![
            row![brand(33.0), text("LitePaste").size(19)]
                .spacing(10)
                .align_y(Center)
                .padding([10, 12]),
            space().height(9),
        ]
        .spacing(6)
        .padding([14, 12])
        .width(196);
        for tab in Tab::ALL {
            let (_, label, glyph) = tab.label();
            let selected = p.tab == tab;
            let symbol = if selected {
                accent_icon(glyph, 18.0)
            } else {
                icon(glyph, 18.0)
            };
            let item = row![symbol, text(label).size(14)]
                .spacing(12)
                .align_y(Center);
            sidebar = sidebar.push(
                button(item)
                    .width(Fill)
                    .padding([11, 14])
                    .on_press(Msg::Prefs(P::Select(tab)))
                    .style(move |theme, status| {
                        let p = palette(theme);
                        let hover =
                            matches!(status, button::Status::Hovered | button::Status::Pressed);
                        button::Style {
                            background: (selected || hover).then_some(
                                if selected {
                                    p.accent.scale_alpha(0.13)
                                } else {
                                    p.hover
                                }
                                .into(),
                            ),
                            text_color: if selected { p.blue() } else { p.text },
                            border: border::rounded(9),
                            ..Default::default()
                        }
                    }),
            );
        }
        let version = format!("v{}  ·  {mode}", env!("CARGO_PKG_VERSION"));
        let left = container(
            sidebar.push(space().height(Fill)).push(line()).push(
                container(text(version).size(12).style(|theme| text::Style {
                    color: Some(palette(theme).muted),
                }))
                .padding([6, 10]),
            ),
        )
        .height(Fill)
        .style(|theme| container::Style {
            background: Some(palette(theme).sidebar.into()),
            ..Default::default()
        });
        let hint = if p.recording.is_some() {
            "按下组合键录制 · Esc 取消"
        } else if p.pending.is_some() {
            "Esc 取消"
        } else {
            "Ctrl+Tab 切页 · Ctrl+S 保存 · Esc 关闭"
        };
        let title = row![text(p.tab.label().1).size(21).width(Fill), muted(hint)]
            .align_y(Center)
            .padding([18, 24]);
        let content = if let Some(pending) = &p.pending {
            self.confirmation(pending)
        } else {
            match p.tab {
                Tab::General => self.general_prefs(),
                Tab::Clipboard => self.clipboard_prefs(),
                Tab::History => self.history_prefs(),
                Tab::Ocr => self.ocr_prefs(),
                Tab::Privacy => self.privacy_prefs(),
                Tab::Keys => self.key_prefs(),
                Tab::About => self.about_prefs(),
            }
        };
        let scroll = scrollable(
            column![content, space().height(10)]
                .padding([4, 24])
                .width(Fill),
        )
        .id("prefs-scroll")
        .width(Fill)
        .height(Fill);
        let mut right = column![title, scroll].width(Fill).height(Fill);
        let error = p.busy.is_none() && p.save_error.is_some();
        let status = p
            .busy
            .or(p.save_error.as_deref())
            .unwrap_or(self.status.as_str());
        if !status.is_empty() {
            let mut bar = row![text(status).size(13).width(Fill)]
                .spacing(12)
                .align_y(Center);
            if error && p.dirty() && !self.saving {
                bar = bar.push(btn("放弃修改", P::DiscardDraft));
            }
            right = right.push(
                container(bar)
                    .width(Fill)
                    .padding([10, 24])
                    .style(move |theme| {
                        let p = palette(theme);
                        let foreground = if error {
                            p.danger()
                        } else {
                            status_color(theme, status)
                        };
                        container::Style {
                            background: Some(
                                if error {
                                    foreground.scale_alpha(0.10)
                                } else {
                                    p.soft
                                }
                                .into(),
                            ),
                            text_color: Some(foreground),
                            ..Default::default()
                        }
                    }),
            );
        }
        container(row![left, right])
            .width(Fill)
            .height(Fill)
            .style(|theme| {
                let p = palette(theme);
                container::Style {
                    background: Some(p.bg.into()),
                    text_color: Some(p.text),
                    ..Default::default()
                }
            })
            .into()
    }

    fn general_prefs(&self) -> Element<'_, Msg> {
        let cfg = &self.cfg;
        let system = &self.prefs.system;
        let access = if system.elevated {
            field("当前权限", "", muted("管理员"))
        } else {
            field("当前权限", "标准用户", run("以管理员身份重启", Job::Admin))
        };
        let appearance = group(column![
            field(
                "外观模式",
                "",
                choice(
                    &cfg.theme_mode,
                    &[
                        ("system", "跟随系统"),
                        ("dark", "石墨深色"),
                        ("light", "素纸浅色")
                    ],
                    S::Theme
                )
            ),
            line(),
            field(
                "窗口材质",
                "不支持时使用纯色",
                choice(
                    &cfg.window_backdrop,
                    &[
                        ("mica", "Win11 云母"),
                        ("acrylic", "亚克力"),
                        ("solid", "纯色")
                    ],
                    S::Backdrop
                )
            ),
            line(),
            field(
                "渲染引擎",
                "切换后下次启动生效",
                choice(
                    &cfg.renderer_backend,
                    &[("tiny-skia", "轻量软件 (推荐)"), ("wgpu", "GPU 加速")],
                    S::Renderer
                )
            ),
            field(
                "在任务栏保留面板图标",
                "",
                switch(cfg.show_taskbar_icon, S::Taskbar)
            ),
        ]);
        let startup = group(column![
            access,
            line(),
            field(
                "启动时请求管理员权限",
                "",
                switch(cfg.run_as_admin, S::Admin)
            ),
            field(
                "开机静默启动",
                "",
                toggler(system.autostart)
                    .size(19)
                    .on_toggle(|_| Msg::Prefs(P::Run(Job::AutoStart)))
                    .style(switch_style)
            ),
            field(
                "启动时检查新版本",
                "",
                switch(cfg.auto_check_update, S::Update)
            ),
        ]);
        column![heading("外观"), appearance, heading("启动与权限"), startup]
            .spacing(11)
            .into()
    }

    fn clipboard_prefs(&self) -> Element<'_, Msg> {
        let c = &self.cfg;
        let click = if c.single_click_paste {
            "single"
        } else {
            c.auto_paste.as_str()
        };
        let behavior = match click {
            "single" => "释放鼠标时粘贴，拖拽时不触发",
            "off" => "写入剪贴板，不自动粘贴",
            _ => "单击选中，双击粘贴到目标窗口",
        };
        let card = group(column![
            field(
                "鼠标点击行为",
                behavior,
                choice(
                    click,
                    &[
                        ("double", "双击粘贴"),
                        ("single", "单击粘贴"),
                        ("off", "仅复制")
                    ],
                    S::Click
                )
            ),
            line(),
            field(
                "卡片密度",
                "",
                choice(
                    &c.card_density,
                    &[("comfortable", "舒适"), ("compact", "紧凑")],
                    S::Density
                )
            ),
            field(
                "卡片快捷键角标",
                "",
                choice(
                    &c.shortcut_badges,
                    &[
                        ("hide", "隐藏 (默认)"),
                        ("hold_ctrl", "按住 Ctrl 显示"),
                        ("always", "始终显示")
                    ],
                    S::ShortcutBadges
                )
            ),
            field(
                "唤醒位置",
                "光标不可用时跟随鼠标",
                choice(
                    &c.window_position,
                    &[
                        ("caret", "输入光标"),
                        ("follow", "鼠标"),
                        ("remember", "上次位置"),
                        ("center", "居中")
                    ],
                    S::Position
                )
            ),
            line(),
            field(
                "点击外部区域自动收起",
                "",
                switch(c.blur_auto_hide, S::HideOnBlur)
            ),
            field(
                "粘贴后更新记录时间",
                "",
                switch(c.auto_sort_on_paste, S::UpdateOnPaste)
            ),
            field(
                "复制新内容时播放提示音",
                "",
                row![
                    run("试听提示音", Job::Sound),
                    switch(c.copy_sound, S::CopySound)
                ]
                .spacing(14)
                .align_y(Center)
            ),
        ]);
        let show = group(column![
            field(
                "唤醒时回到列表顶部",
                "",
                switch(c.back_top_on_show, S::ScrollTop)
            ),
            field(
                "唤醒时切回全部分类",
                "",
                switch(c.show_all_on_show, S::ResetFilters)
            ),
            field(
                "默认聚焦搜索框",
                "",
                switch(c.default_focus_search, S::FocusSearch)
            ),
            field(
                "收起面板时清空搜索词",
                "",
                switch(c.auto_clear_search, S::ClearSearch)
            ),
            line(),
            field(
                "保存非空备注时加入收藏",
                "",
                switch(c.auto_favorite_on_note, S::FavoriteNote)
            ),
            field(
                "删除普通记录前确认",
                "",
                switch(c.confirm_delete, S::ConfirmDelete)
            ),
        ]);
        column![card, heading("唤醒与记录管理"), show]
            .spacing(13)
            .into()
    }

    fn history_prefs(&self) -> Element<'_, Msg> {
        let p = &self.prefs;
        let s = &p.system;
        let mut controls = row![
            run("更改存储目录…", Job::Directory),
            run("打开目录", Job::OpenDirectory)
        ]
        .spacing(8);
        if s.custom {
            controls = controls.push(run("恢复默认目录…", Job::ResetDirectory));
        }
        let limits = group(column![
            field(
                "默认排序",
                "置顶记录始终优先",
                choice(
                    &self.cfg.sort_mode,
                    &[
                        ("updated", "最近更新"),
                        ("created", "最新添加"),
                        ("use_count", "使用次数")
                    ],
                    S::Sort
                )
            ),
            line(),
            row![
                text("最多保留").size(14),
                input(Field::Count, &p.count, "0")
                    .width(75)
                    .on_submit(Msg::Prefs(P::SaveHistory)),
                muted("条"),
                input(Field::Days, &p.days, "0")
                    .width(70)
                    .on_submit(Msg::Prefs(P::SaveHistory)),
                muted("天"),
                space().width(Fill),
                primary("保存限制", P::SaveHistory)
            ]
            .spacing(8)
            .align_y(Center),
            muted("0 表示不限。超限后会自动清理，收藏和置顶记录保留。"),
        ]);
        let storage = group(column![
            field(
                "存储目录",
                "",
                text(s.data_label).size(13).style(|theme| text::Style {
                    color: Some(palette(theme).blue())
                })
            ),
            container(
                text(if self.demo {
                    "演示专用目录"
                } else {
                    &s.data_path
                })
                .size(13)
            )
            .padding(10)
            .width(Fill)
            .style(|theme| container::Style {
                background: Some(palette(theme).bg.into()),
                border: border::rounded(7),
                ..Default::default()
            }),
            controls,
        ]);
        let clear = group(column![field(
            "清空历史记录",
            "保留收藏和置顶记录",
            action("清空未收藏记录…", Msg::Open(Page::Clear), Tone::Danger)
        )]);
        column![limits, storage, clear].spacing(14).into()
    }

    fn ocr_prefs(&self) -> Element<'_, Msg> {
        let cfg = &self.cfg;
        let p = &self.prefs;
        let engines = group(column![
            field("自动识别新截图", "", switch(cfg.enable_ocr, S::Ocr)),
            line(),
            field(
                "识别引擎",
                "",
                choice(
                    &cfg.ocr_backend,
                    &[
                        ("local_onnx", "PP-OCRv5"),
                        ("win_native", "Windows"),
                        ("openai_vision", "OpenAI Vision")
                    ],
                    S::Engine
                )
            ),
        ]);
        let options = match cfg.ocr_backend.as_str() {
            "openai_vision" => {
                let mut key_actions = row![run("绑定密钥", Job::SaveKey)].spacing(8);
                if p.system.has_key {
                    key_actions = key_actions.push(run("清除", Job::ClearKey));
                }
                let hint = if p.system.has_key {
                    "本机已保存密钥，留空不更改"
                } else {
                    "API Key"
                };
                group(column![
                    muted(
                        "识别时图片将发送到所填接口。密钥使用 Windows DPAPI 加密并绑定接口来源。"
                    ),
                    input(Field::Url, &p.url, "API 地址，公网需使用 HTTPS"),
                    input(Field::Model, &p.model, "模型名称"),
                    input(Field::Prompt, &p.prompt, "提示词，留空使用默认值"),
                    row![primary("保存接口设置", P::SaveVision), space().width(Fill)]
                        .align_y(Center),
                    line(),
                    row![input(Field::Key, &p.key, hint).secure(true), key_actions].spacing(8),
                    field(
                        "自动发送截图识别",
                        "仅在开启自动识别新截图时生效",
                        switch(cfg.ocr_vision_auto, S::AutoVision)
                    ),
                ])
            }
            "win_native" => group(column![muted(
                "调用 Windows 自带的 OCR 引擎，支持的语言取决于本机已安装的语言包。"
            )]),
            _ => {
                let model = if cfg.ocr_model_dir.is_empty() {
                    "使用随包离线模型"
                } else {
                    &cfg.ocr_model_dir
                };
                let engine = if cfg.ocr_rapidocr_exe.is_empty() {
                    "默认使用内置识别进程"
                } else {
                    &cfg.ocr_rapidocr_exe
                };
                group(column![
                    field(
                        "PP-OCRv5 模型目录",
                        model,
                        row![
                            run("选择目录…", Job::PickModel),
                            btn("重置", P::Set(S::ResetModel))
                        ]
                        .spacing(8)
                    ),
                    line(),
                    field(
                        "外部 RapidOCR-json.exe",
                        engine,
                        row![
                            run("选择程序…", Job::PickExecutable),
                            btn("清除", P::Set(S::ResetExecutable))
                        ]
                        .spacing(8)
                    ),
                    muted("外部程序将读取待识别图片，请仅使用可信的本机程序。"),
                ])
            }
        };
        let check = group(column![field(
            "识别自检",
            &self.ocr_report,
            primary("一键自检", P::SelfTest)
        )]);
        column![engines, options, check].spacing(14).into()
    }

    fn privacy_prefs(&self) -> Element<'_, Msg> {
        let p = &self.prefs;
        let privacy = group(column![
            field(
                "有备注时默认隐藏原内容（显示备注）",
                "卡片显示备注，粘贴仍使用原内容。悬停时点击眼睛可临时查看原内容。",
                container(switch(self.cfg.mask_with_note, S::MaskWithNote)).id("mask-with-note")
            ),
            line(),
            field(
                "自动跳过敏感凭据不录",
                "仅针对新复制的内容。检测到密钥、令牌等凭据时不写入历史。",
                container(switch(self.cfg.secret_policy == "skip", S::SkipSecrets))
                    .id("skip-secrets")
            ),
            line(),
            field(
                "防截屏与录屏捕获",
                "请求 Windows 从屏幕捕获中排除三个窗口，效果取决于捕获方式。",
                switch(self.cfg.prevent_capture, S::PreventCapture)
            ),
            line(),
            text("排除指定应用").size(14),
            row![
                input(
                    Field::Excluded,
                    &p.excluded,
                    "例如 KeePass.exe, Bitwarden.exe"
                )
                .id("excluded-apps")
                .on_submit(Msg::Prefs(P::SavePrivacy)),
                btn("保存", P::SavePrivacy)
            ]
            .spacing(8),
        ]);
        let backup = group(column![
            field(
                "加密备份",
                "新备份使用 LPBACKUP0002 格式",
                toggler(p.show_passwords)
                    .size(19)
                    .label("显示密码")
                    .text_size(13)
                    .on_toggle(|show| Msg::Prefs(P::ShowPasswords(show)))
                    .style(switch_style)
            ),
            row![
                input(Field::Password, &p.password, "备份密码").secure(!p.show_passwords),
                input(Field::Confirm, &p.confirm, "再次输入，仅导出时需要")
                    .secure(!p.show_passwords)
            ]
            .spacing(8),
            row![
                primary("导出备份", P::Run(Job::Export)),
                run("合并导入", Job::Merge),
                space().width(Fill),
                danger("覆盖恢复…", P::Run(Job::PickOverwrite))
            ]
            .spacing(8),
        ]);
        let import = group(column![field(
            "EcoPaste 历史记录",
            "从已有的本地数据导入",
            action("从 EcoPaste 导入…", Msg::Open(Page::Import), Tone::Default)
        )]);
        column![privacy, backup, import].spacing(14).into()
    }

    fn key_prefs(&self) -> Element<'_, Msg> {
        let cfg = &self.cfg;
        let p = &self.prefs;
        let live = win_hooks::health_snapshot();
        let mut globals = Column::new();
        let bindings = [
            (&cfg.wake_hotkey, &live.wake_hotkey),
            (&cfg.settings_hotkey, &live.settings_hotkey),
            (&cfg.pause_hotkey, &live.pause_hotkey),
        ];
        for (spec, (stored, active)) in GLOBAL_SPECS.into_iter().zip(bindings) {
            let occupied = !self.demo && live.host_alive && !stored.is_empty() && stored != active;
            globals = globals.push(field(
                spec.label,
                "",
                keycap::binding(
                    spec.id,
                    stored,
                    p.recording == Some(spec.id),
                    p.pulse,
                    occupied,
                ),
            ));
        }
        let bindings = |specs: &[ShortcutSpec]| {
            let mut local = Column::new();
            for spec in specs {
                let keys = cfg.panel_shortcuts.get(spec.id).unwrap_or_default();
                local = local.push(field(
                    spec.label,
                    "",
                    keycap::binding(spec.id, keys, p.recording == Some(spec.id), p.pulse, false),
                ));
            }
            group(local)
        };
        let hint = |label: &'static str, keys: &'static str| {
            row![text(label).size(13).width(Fill), muted(keys)].align_y(Center)
        };
        column![
            row![
                container(muted("单击键帽录制，Esc 取消，退格键清空可选项。")).width(Fill),
                btn("全部恢复默认", P::ResetKeys)
            ]
            .align_y(Center),
            heading("全局系统热键"),
            group(globals),
            heading("键盘导航"),
            group(column![
                hint("选择记录 · 切换类型", "↑ / ↓  ·  ← / →"),
                hint("切换分组", "Tab / Shift+Tab"),
                hint("打开记录菜单", "Shift+F10 / 菜单键"),
                hint("筛选来源 · 管理分组", "Ctrl+L  ·  Ctrl+G"),
                muted("Ctrl+L 和 Ctrl+G 如已绑定面板动作，优先执行自定义动作。"),
                line(),
                hint("菜单移动 · 首尾", "↑ / ↓ 或 Tab / Shift+Tab  ·  Home / End"),
                hint("执行 · 返回", "Enter  ·  Esc"),
                hint("设置切页", "Ctrl+Tab / Ctrl+Shift+Tab"),
                hint("保存设置草稿", "Ctrl+S"),
                muted("API Key 需单独绑定。备份密码不会自动保存。")
            ]),
            heading("面板快捷键"),
            bindings(&PANEL_SPECS),
            heading("快速粘贴与类型切换"),
            bindings(&EXTENDED_SPECS)
        ]
        .spacing(11)
        .into()
    }

    fn about_prefs(&self) -> Element<'_, Msg> {
        let p = &self.prefs;
        let version = format!(
            "v{}  ·  {}",
            env!("CARGO_PKG_VERSION"),
            if self.demo {
                "演示模式"
            } else {
                p.system.mode
            }
        );
        let details = group(column![
            row![
                brand(50.0),
                column![
                    text("LitePaste").size(19),
                    text(version).size(13).style(|theme| text::Style {
                        color: Some(palette(theme).muted)
                    })
                ]
                .spacing(4)
                .width(Fill),
                btn("检查更新", P::AutoUpdate)
            ]
            .align_y(Center)
            .spacing(13),
            muted("剪贴板历史保存在本机。选择 Vision 识别时，图片将发送到你指定的服务。"),
            row![run("隐私说明", Job::Privacy), run("开源声明", Job::Notices)].spacing(8),
        ]);
        let mut body = column![details].spacing(13);
        if !p.update.is_empty() {
            let mut details = column![muted(&p.update)];
            if let Some(release) = &p.release {
                let install = p
                    .system
                    .install
                    .is_some_and(|mode| release.can_self_update(mode));
                let mut actions = row![run("版本详情", Job::OpenRelease)].spacing(8);
                if install {
                    actions = actions.push(primary("立即原地更新…", P::Run(Job::Install)));
                }
                details = details.push(actions);
            }
            body = body.push(group(details));
        }
        let summary = if self.demo {
            "演示模式不读取本机诊断信息"
        } else if p.summary.is_empty() {
            "尚未获取诊断信息"
        } else {
            &p.summary
        };
        let diagnostics = group(column![
            container(text(summary).font(Font::with_name("Consolas")).size(14))
                .width(Fill)
                .padding(12)
                .style(|theme| container::Style {
                    background: Some(palette(theme).bg.into()),
                    border: border::rounded(8),
                    ..Default::default()
                }),
            row![
                run("刷新诊断", Job::Diagnostics),
                run("复制脱敏诊断报告", Job::CopyReport)
            ]
            .spacing(8),
        ]);
        body.push(heading("系统健康与诊断"))
            .push(diagnostics)
            .into()
    }

    fn confirmation<'a>(&'a self, pending: &'a Pending) -> Element<'a, Msg> {
        let (title, body) = match pending {
            Pending::Directory(path, alternative) => {
                let mut actions = row![btn("取消", P::Cancel), space().width(Fill)].spacing(8);
                let description = match alternative {
                    Some(Transfer::Load) => {
                        actions = actions.push(run("加载已有数据", Job::Transfer(Transfer::Load, path.clone())));
                        "加载已有数据会保留原库。迁移将把当前数据合并到目标库，成功后清理原库。"
                    }
                    Some(Transfer::Initialize) => {
                        actions = actions.push(run("初始化新库", Job::Transfer(Transfer::Initialize, path.clone())));
                        "初始化将保留原库并创建空库。迁移将转移当前数据，成功后清理原库。"
                    }
                    _ => "该位置只能迁移。普通非空目录会使用 LitePasteData 子目录，迁移成功后清理原库。初始化新库请另选空目录。",
                };
                return group(column![
                    text("切换存储目录").size(16),
                    text(path.display().to_string()).size(13),
                    muted(description),
                    line(),
                    actions.push(primary(
                        "迁移当前数据",
                        P::Run(Job::Transfer(Transfer::Migrate, path.clone()))
                    )),
                ]);
            }
            Pending::Danger(Job::Overwrite(path)) => (
                "覆盖恢复历史记录？",
                format!(
                    "将使用以下备份替换当前历史与图片，未备份的数据可能丢失。\n{}",
                    path.display()
                ),
            ),
            Pending::Danger(Job::ClearKey) => (
                "清除本机 API Key？",
                "需要重新输入密钥才能继续使用须认证的接口。".into(),
            ),
            Pending::Danger(Job::Admin) => (
                "以管理员身份重启？",
                "确认后将请求 Windows 授权并重启 LitePaste。".into(),
            ),
            Pending::Danger(Job::Install) => (
                "立即更新？",
                "将下载并校验新版本，校验通过后退出并安装。".into(),
            ),
            Pending::Danger(Job::ResetDirectory) => (
                "恢复到默认目录？",
                "将迁移当前历史，默认目录中已有的数据会合并保留。".into(),
            ),
            Pending::AutoVision => (
                "自动发送新截图？",
                format!(
                    "自动识别开启时，新采集的图片会发送到当前接口。\n{}",
                    self.cfg.ocr_vision_url
                ),
            ),
            Pending::RestoreDefaults => (
                "恢复全部快捷键？",
                "自定义按键将重置，唤醒键将恢复为 Win+V。".into(),
            ),
            _ => return btn("取消", P::Cancel),
        };
        let confirm = if matches!(pending, Pending::Danger(Job::Overwrite(_) | Job::ClearKey)) {
            danger("确认执行", P::Confirm)
        } else {
            primary("确认", P::Confirm)
        };
        group(column![
            text(title).size(17),
            text(body).size(14),
            space().height(6),
            line(),
            row![space().width(Fill), btn("取消", P::Cancel), confirm].spacing(8)
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::sample;
    use iced::Size;
    use iced_test::{selector, Simulator};

    #[test]
    fn privacy_switches_control_note_display_and_skipping_independently() {
        let mut app = sample("privacy-switches");
        app.prefs.tab = Tab::Privacy;
        for enabled in [true, false] {
            app.cfg.mask_with_note = enabled;
            app.cfg.secret_policy = if enabled { "off" } else { "skip" }.into();
            let mut ui = Simulator::with_size(
                iced::Settings::default(),
                Size::new(780., 560.),
                app.preferences_view(),
            );
            assert!(ui.find("有备注时默认隐藏原内容（显示备注）").is_ok());
            assert!(ui.find("自动跳过敏感凭据不录").is_ok());
            ui.click(selector::id("mask-with-note")).unwrap();
            ui.click(selector::id("skip-secrets")).unwrap();
            assert!(matches!(
                ui.into_messages().collect::<Vec<_>>().as_slice(),
                [Msg::Prefs(P::Set(S::MaskWithNote(mask))), Msg::Prefs(P::Set(S::SkipSecrets(skip)))]
                    if *mask != enabled && *skip == enabled
            ));
        }
    }
}
