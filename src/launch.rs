use litepaste_core::{diagnostics, storage::Storage};
use std::path::Path;

#[derive(Default)]
struct LaunchOptions<'a> {
    diagnose: bool,
    output: Option<&'a Path>,
    tag: Option<&'a str>,
    safe_mode: bool,
    wait: bool,
    demo: bool,
    hidden: bool,
    settings: bool,
    query: &'a str,
    theme: Option<&'a str>,
    renderer: Option<&'a str>,
    size: Option<(i32, i32)>,
}

impl<'a> LaunchOptions<'a> {
    fn parse(args: &'a [String]) -> Result<Self, &'static str> {
        let mut options = Self::default();
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            match arg {
                "--diagnose" => options.diagnose = true,
                "--diagnose-out" => {
                    let path = args
                        .next()
                        .filter(|v| !v.is_empty() && !v.starts_with("--"))
                        .ok_or("--diagnose-out 缺少输出路径")?;
                    options.diagnose = true;
                    options.output = Some(Path::new(path));
                }
                "--instance-id" => {
                    let tag = args.next().ok_or("--instance-id 缺少标签")?;
                    if options.tag.is_some()
                        || !(1..=24).contains(&tag.len())
                        || tag.starts_with("--")
                        || !tag
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    {
                        return Err("实例标签必须为 1–24 个 ASCII 字母、数字、下划线或连字符");
                    }
                    options.tag = Some(tag);
                }
                "--safe-mode" => options.safe_mode = true,
                "--wait-prev" => options.wait = true,
                "--demo" => options.demo = true,
                "--hidden" => options.hidden = true,
                "--settings" => options.settings = true,
                "--renderer" => {
                    options.renderer = match args.next() {
                        Some(value @ ("tiny-skia" | "wgpu")) => Some(value),
                        _ => return Err("--renderer 需要 tiny-skia 或 wgpu"),
                    };
                }
                "--dark" => options.theme = Some("dark"),
                "--light" => options.theme = Some("light"),
                "--query" => options.query = args.next().ok_or("缺少搜索词")?,
                "--size" => {
                    let (width, height) = args
                        .next()
                        .and_then(|s| s.split_once('x'))
                        .ok_or("窗口尺寸示例 440x660")?;
                    options.size = Some((
                        width.parse().map_err(|_| "无效宽度")?,
                        height.parse().map_err(|_| "无效高度")?,
                    ));
                }
                _ => {}
            }
        }
        Ok(options)
    }
}

fn renderer_order(choice: &str) -> &'static str {
    match choice {
        "wgpu" => "wgpu,tiny-skia",
        _ => "tiny-skia,wgpu",
    }
}

fn preopen_report() -> Result<String, String> {
    Ok(diagnostics::collect_preopen_diagnostics(
        &Storage::bootstrap_dir()?,
        &Storage::app_config_dir()?,
        Storage::portable_root().is_some(),
    ))
}

pub(crate) fn emit_cli_stdout(report: &str) {
    use std::io::Write;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        extern "system" {
            fn AttachConsole(dwProcessId: u32) -> i32;
        }
        let handle = std::io::stdout().as_raw_handle();
        if handle.is_null() || handle as isize == -1 {
            unsafe {
                let _ = AttachConsole(u32::MAX);
            }
        }
    }
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{report}");
    let _ = out.flush();
}

fn write_diagnostics(path: &Path, report: &str) -> std::io::Result<()> {
    use std::io::Write;
    let name = path
        .file_name()
        .ok_or(std::io::ErrorKind::InvalidInput)?
        .to_string_lossy();
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "litepaste.db" | "litepaste.db-wal" | "litepaste.db-shm" | "litepaste.db-journal"
    ) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let mut file = std::fs::File::create_new(&tmp)?;
    let result = file
        .write_all(report.as_bytes())
        .and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

use crate::{history, preferences::PrefsMsg, App, Msg, Page};
use iced::{window, Font, Task};
use litepaste_core::{ocr, win_hooks as hooks};

pub const FONT: Font = Font::with_name("Microsoft YaHei UI");

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--ocr-worker") {
        return ocr::worker::run_stdio_worker();
    }
    if args.get(1).map(String::as_str) == Some("--apply-update") {
        return litepaste_core::updater::run_apply_update_cli(&args);
    }
    let options = LaunchOptions::parse(&args[1..])?;
    if options.diagnose {
        let report = preopen_report()?;
        if let Some(path) = options.output {
            write_diagnostics(path, &report)?;
        }
        emit_cli_stdout(&report);
        return Ok(());
    }
    let _guard = if options.demo {
        None
    } else {
        let Some(lock) = hooks::acquire_single_instance(options.tag, options.wait) else {
            return Ok(());
        };
        Some(lock)
    };
    unsafe {
        use ::windows::Win32::UI::HiDpi::*;
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let storage = if options.demo {
        let dir = std::env::current_exe()?.with_file_name("LitePaste-demo");
        let storage = Storage::open_at(dir)?;
        history::seed_demo(&storage)?;
        storage
    } else {
        diagnostics::install_panic_hook(Storage::app_config_dir()?);
        if options.safe_mode {
            // 启动迁移先于窗口和监听线程，安全模式必须在打开数据库前生效。
            hooks::set_capture_paused(true);
        }
        Storage::open()?
    };
    let mut cfg = storage.load_settings();
    // 在 Iced 及 Win32 工作线程启动前一次性选择后端，命令行覆盖只在本次运行生效。
    if std::env::var_os("ICED_BACKEND").is_none() && std::env::var_os("WGPU_BACKEND").is_none() {
        let choice = options.renderer.unwrap_or(&cfg.renderer_backend);
        std::env::set_var("ICED_BACKEND", renderer_order(choice));
    }
    if !options.demo
        && !options.safe_mode
        && options.tag.is_none()
        && cfg.run_as_admin
        && !hooks::is_current_process_elevated()
        && !args.iter().any(|s| s == "--no-elevate")
        && hooks::restart_as_admin().is_ok()
    {
        return Ok(());
    }
    let (x, y) = hooks::cursor_position();
    storage.migrate_window_dip(&mut cfg, hooks::monitor_work_area(x, y).1)?;
    if let Some(theme) = options.theme {
        cfg.theme_mode = theme.into();
    }
    if let Some((w, h)) = options.size {
        cfg.win_width = w.clamp(380, 4096);
        cfg.win_height = h.clamp(440, 4096);
    }
    let demo = options.demo;
    let probe = demo && !options.settings && args.iter().any(|arg| arg == "--bench-scroll");
    let protected =
        options.safe_mode || storage.is_degraded_fallback() || storage.is_policy_untrusted();
    let query = options.query.to_owned();
    let hidden = options.hidden;
    let safe_mode = options.safe_mode;
    let settings = options.settings;
    let result = iced::daemon(
        move || {
            let mut app = App::new(storage.clone(), cfg.clone(), demo, protected);
            if probe {
                app.probe = Some(Default::default());
            }
            app.safe_mode = safe_mode;
            app.history.query.clone_from(&query);
            let mut tasks = Vec::new();
            if !demo {
                tasks.push(app.listen());
            }
            if !demo && !protected && cfg.auto_check_update {
                tasks.push(Task::done(Msg::Prefs(PrefsMsg::AutoUpdate)));
            }
            if settings {
                tasks.push(app.open_prefs(Page::Settings));
            } else if demo
                || !hidden
                || storage.is_degraded_fallback()
                || storage.is_policy_untrusted()
            {
                tasks.push(app.show(hooks::last_external_hwnd(), hooks::cursor_position()));
            }
            (app, Task::batch(tasks))
        },
        App::update,
        App::view,
    )
    .title(App::title)
    .style(|_: &App, theme: &iced::Theme| iced::theme::Style {
        background_color: iced::Color::TRANSPARENT,
        text_color: crate::skin::palette(theme).text,
    })
    .default_font(FONT)
    .theme(|app: &App, _: window::Id| app.theme())
    .subscription(App::subscription)
    .run();
    if !demo {
        hooks::shutdown_win_service();
    }
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_override_validates_without_changing_preferences() {
        let args = ["--renderer".into(), "wgpu".into()];
        let parsed = LaunchOptions::parse(&args).unwrap();
        assert_eq!(renderer_order(parsed.renderer.unwrap()), "wgpu,tiny-skia");
        assert_eq!(renderer_order("tiny-skia"), "tiny-skia,wgpu");
        assert!(LaunchOptions::parse(&args[..1]).is_err());
        assert!(LaunchOptions::parse(&["--renderer".into(), "auto".into()]).is_err());
    }
}
