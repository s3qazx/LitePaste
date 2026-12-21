//! 设置相关的文件、系统和数据库操作。所有入口由后台任务调用。
use super::Pending;
use litepaste_core::{
    backup::{self, RelocateKind, RestoreMode},
    clipboard, diagnostics, fs_guard, ocr, secrets, sound,
    storage::Storage,
    updater::{self, ReleaseInfo},
    win_hooks as hooks,
};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

#[derive(Default, Clone)]
pub struct SystemInfo {
    pub elevated: bool,
    pub autostart: bool,
    pub has_key: bool,
    pub custom: bool,
    pub data_path: String,
    pub data_label: &'static str,
    pub mode: &'static str,
    pub install: Option<updater::InstallMode>,
}

impl SystemInfo {
    pub fn load(storage: &Storage) -> Self {
        let mode = updater::detect_install_mode();
        Self {
            elevated: hooks::is_current_process_elevated(),
            autostart: hooks::is_autostart_enabled(),
            has_key: storage
                .paths
                .config_dir
                .as_ref()
                .is_some_and(|dir| secrets::has_ocr_api_key(dir)),
            custom: storage.is_custom_data_dir(),
            data_path: storage.data_dir().display().to_string(),
            data_label: storage.data_dir_mode_label(),
            mode: mode.label(Storage::portable_root().is_some()),
            install: Some(mode),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transfer {
    Migrate,
    Load,
    Initialize,
}

#[derive(Clone)]
pub enum Job {
    Admin,
    AutoStart,
    Sound,
    Directory,
    ResetDirectory,
    Transfer(Transfer, PathBuf),
    OpenDirectory,
    PickModel,
    PickExecutable,
    SaveKey,
    ClearKey,
    Export,
    Merge,
    PickOverwrite,
    Overwrite(PathBuf),
    Privacy,
    Notices,
    Install,
    OpenRelease,
    Diagnostics,
    CopyReport,
}

impl Job {
    pub fn requires_trusted_policy(&self) -> bool {
        // 目录切换由内核验证策略锚点，允许离线保护模式重新连接原库。
        matches!(self, Self::Merge | Self::Overwrite(_) | Self::Export)
    }

    pub fn maintenance(&self) -> bool {
        matches!(
            self,
            Self::Transfer(..)
                | Self::ResetDirectory
                | Self::Merge
                | Self::Overwrite(_)
                | Self::Export
        )
    }
    pub fn progress(&self) -> &'static str {
        match self {
            Self::Diagnostics => "正在检查本机状态…",
            Self::Install => "正在下载并校验更新文件…",
            Self::Transfer(..) | Self::ResetDirectory => "正在切换数据目录，请勿退出…",
            Self::Export => "正在导出备份…",
            Self::Merge | Self::Overwrite(_) => "正在验证并恢复备份，请勿退出…",
            _ => "正在处理…",
        }
    }
}

pub struct Context {
    pub storage: Storage,
    pub endpoint: String,
    pub release: Option<ReleaseInfo>,
    pub report: String,
    pub secret: Zeroizing<String>,
}

#[derive(Clone)]
pub enum Reply {
    Done(String),
    Reload(String),
    Key(bool),
    AutoStart(bool),
    Model(PathBuf),
    Engine(PathBuf),
    Pending(Pending),
    Exit,
    Diagnostics(String, String),
}

fn transfer(report: backup::RelocateReport) -> Reply {
    let mut status = match report.kind {
        RelocateKind::Loaded => "已加载所选目录中的历史记录",
        RelocateKind::Initialized => "已在新目录初始化空库",
        RelocateKind::Unchanged => "所选目录就是当前存储目录",
        RelocateKind::ResetToDefault { merged: true } => "已恢复到默认目录并合并历史记录",
        RelocateKind::ResetToDefault { merged: false } => "已恢复到默认目录",
        RelocateKind::MergedExisting => "已迁移并合并现有数据库",
        RelocateKind::Migrated => "数据迁移完成",
        RelocateKind::CreatedSubfolder { merged: true } => "已迁移到独立子目录并合并数据",
        RelocateKind::CreatedSubfolder { merged: false } => "已迁移到独立子目录",
    }
    .to_owned();
    if report.cleanup_incomplete {
        status.push_str("，旧文件待清理");
    }
    if report.rich_conflict_preserved {
        status.push_str("，冲突的富文本已保留");
    }
    Reply::Reload(status)
}

fn health(storage: &Storage) -> Result<Reply, String> {
    let config = storage
        .paths
        .config_dir
        .as_deref()
        .ok_or("配置目录不可用")?;
    let raw = diagnostics::collect_preopen_diagnostics(
        &storage.paths.bootstrap,
        config,
        Storage::portable_root().is_some(),
    );
    let mut json: serde_json::Value = serde_json::from_str(&raw).map_err(|_| "诊断数据格式错误")?;
    let hooks = hooks::health_snapshot();
    let listener = if !hooks.clipboard_listener {
        "不可用"
    } else if hooks::is_capture_paused() {
        "已暂停"
    } else {
        "正常"
    };
    let keyboard = if hooks.keyboard_hook {
        "正常"
    } else {
        "不可用"
    };
    let db = match json["quick_check"].as_str() {
        Some("ok") => "正常",
        Some("failed") => "异常",
        _ => "未验证",
    };
    let fts = match json["clips_fts_and_triggers"].as_bool() {
        Some(true) => "完整",
        Some(false) => "缺失",
        None => "未验证",
    };
    let ready = |key: &str| {
        if json[key] == true {
            "就绪"
        } else {
            "缺失"
        }
    };
    let summary = format!(
        "键盘钩子  {keyboard}       剪贴板监听  {listener}\nSQLite    {db}       FTS5 索引   {fts}\nONNX      {}       随包模型    {}",
        ready("onnxruntime"), ready("ppocr_v5_mobile")
    );
    json["environment"] = serde_json::json!({
        "summary": summary, "host": hooks.host_alive, "tray": hooks.tray_icon,
        "storage_warning": storage.startup_warning().is_some(),
    });
    Ok(Reply::Diagnostics(summary, json.to_string()))
}

fn open_path(path: &Path) -> Result<(), String> {
    use windows::{
        core::{w, HSTRING},
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };
    let target = HSTRING::from(path.as_os_str());
    let result = unsafe { ShellExecuteW(None, w!("open"), &target, None, None, SW_SHOWNORMAL) };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err("无法打开所选文件或目录".into())
    }
}

fn document(name: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if let Some(dir) = exe.parent() {
        let workspace = dir
            .ancestors()
            .find(|p| p.file_name().is_some_and(|part| part == "target"))
            .and_then(Path::parent)
            .filter(|root| root.join("Cargo.toml").is_file());
        for base in std::iter::once(dir).chain(workspace) {
            let path = base.join("docs").join(name);
            if fs_guard::is_regular_non_reparse_file(&path) {
                return open_path(&path);
            }
        }
    }
    clipboard::open_url_or_mailto(
        &format!("https://github.com/s3qazx/LitePaste/blob/master/docs/{name}"),
        false,
    )
}

fn directory_plan(
    selected: PathBuf,
    direct: bool,
    nested: bool,
    empty: bool,
) -> (PathBuf, Option<Transfer>) {
    let drive = fs_guard::is_drive_root(&selected);
    if direct && !drive {
        (selected, Some(Transfer::Load))
    } else if nested {
        // switch_data_dir 要求传入具体数据库目录，不能由内核自动推断子目录。
        (selected.join("LitePasteData"), Some(Transfer::Load))
    } else {
        (selected, (empty && !drive).then_some(Transfer::Initialize))
    }
}

pub fn run(job: Job, ctx: Context) -> Result<Reply, String> {
    let store = &ctx.storage;
    let empty = Reply::Done(String::new());
    match job {
        Job::Admin => {
            hooks::restart_as_admin()?;
            return Ok(Reply::Exit);
        }
        Job::AutoStart => return hooks::toggle_autostart().map(Reply::AutoStart),
        Job::Sound => sound::play_copy_sound(),
        Job::Directory => {
            if let Some(path) = clipboard::choose_data_directory(Some(&store.data_dir()))? {
                if fs_guard::is_unc_like(&path) {
                    return Err("请选择本机存储目录".into());
                }
                fs_guard::ensure_dir_not_reparse(&path, "目标目录")?;
                let subfolder = path.join("LitePasteData");
                let direct = fs_guard::is_regular_non_reparse_file(&path.join("litepaste.db"));
                let nested = !fs_guard::is_reparse_or_symlink(&subfolder)?
                    && fs_guard::is_regular_non_reparse_file(&subfolder.join("litepaste.db"));
                let empty = !direct
                    && !nested
                    && std::fs::read_dir(&path)
                        .map_err(|e| format!("无法读取目标目录：{e}"))?
                        .next()
                        .is_none();
                let (target, alternative) = directory_plan(path, direct, nested, empty);
                if fs_guard::same_local_path(&target, &store.data_dir())
                    && !store.is_degraded_fallback()
                {
                    return Err("所选目录已在使用".into());
                }
                return Ok(Reply::Pending(Pending::Directory(target, alternative)));
            }
        }
        Job::ResetDirectory => return backup::reset_data_dir_to_default(store).map(transfer),
        Job::Transfer(mode, path) => {
            return match mode {
                Transfer::Migrate => backup::relocate_data_dir(store, &path),
                Transfer::Load => backup::switch_data_dir(store, &path, true),
                Transfer::Initialize => backup::switch_data_dir(store, &path, false),
            }
            .map(transfer);
        }
        Job::OpenDirectory => open_path(&store.data_dir())?,
        Job::PickModel => {
            if let Some(path) = clipboard::choose_ocr_model_directory()? {
                let pack = ocr::model_dir::resolve_model_dir(&path)?;
                return Ok(Reply::Model(pack.root_dir));
            }
        }
        Job::PickExecutable => {
            if let Some(path) = clipboard::choose_rapidocr_executable()? {
                if fs_guard::is_unc_like(&path)
                    || !fs_guard::is_regular_non_reparse_file(&path)
                    || !path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                {
                    return Err("请选择本机可信的 RapidOCR-json.exe 文件".into());
                }
                return Ok(Reply::Engine(path));
            }
        }
        Job::SaveKey | Job::ClearKey => {
            let dir = store.paths.config_dir.as_deref().ok_or("配置目录不可用")?;
            if matches!(job, Job::SaveKey) {
                let origin = ocr::vision::endpoint_origin(&ctx.endpoint)?;
                secrets::save_ocr_api_key_for_origin(dir, &origin, ctx.secret.trim())?;
            } else {
                secrets::save_ocr_api_key_for_origin(dir, "", "")?;
            }
            return Ok(Reply::Key(secrets::has_ocr_api_key(dir)));
        }
        Job::Export => {
            if let Some(path) = clipboard::choose_backup_path(true, true)? {
                backup::export(store, &path, ctx.secret)?;
                return Ok(Reply::Done("已导出加密备份".into()));
            }
        }
        Job::Merge => {
            if let Some(path) = clipboard::choose_backup_path(false, !ctx.secret.is_empty())? {
                backup::restore(store, &path, ctx.secret, RestoreMode::Merge)?;
                return Ok(Reply::Reload("备份已合并".into()));
            }
        }
        Job::PickOverwrite => {
            if let Some(path) = clipboard::choose_backup_path(false, true)? {
                return Ok(Reply::Pending(Pending::Danger(Job::Overwrite(path))));
            }
        }
        Job::Overwrite(path) => {
            backup::restore(store, &path, ctx.secret, RestoreMode::Overwrite)?;
            return Ok(Reply::Reload("已从备份恢复数据".into()));
        }
        Job::Privacy => document("PRIVACY.md")?,
        Job::Notices => document("THIRD-PARTY-NOTICES.txt")?,
        Job::Diagnostics => return health(store),
        Job::CopyReport => {
            if ctx.report.is_empty() {
                return Err("请先刷新诊断".into());
            }
            clipboard::write_text_to_clipboard(&ctx.report)?;
            return Ok(Reply::Done("已复制脱敏诊断报告".into()));
        }
        Job::Install | Job::OpenRelease => {
            let release = ctx.release.ok_or("请先检查更新")?;
            if matches!(job, Job::OpenRelease) {
                updater::parse_allowed_github_https_url(&release.html_url)?;
                clipboard::open_url_or_mailto(&release.html_url, false)?;
            } else {
                let mode = updater::detect_install_mode();
                if !release.can_self_update(mode) {
                    return Err("缺少更新包或校验文件".into());
                }
                let staged = updater::download_and_prepare_update(&release, mode, |_| {})?;
                updater::spawn_prepared_update(staged)?;
                return Ok(Reply::Exit);
            }
        }
    }
    Ok(empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_only_operations_supported_by_the_selected_directory() {
        let folder = PathBuf::from(r"D:\history");
        assert_eq!(
            directory_plan(folder.clone(), true, true, false),
            (folder.clone(), Some(Transfer::Load))
        );
        assert_eq!(
            directory_plan(folder.clone(), false, true, false),
            (folder.join("LitePasteData"), Some(Transfer::Load))
        );
        assert_eq!(
            directory_plan(folder.clone(), false, false, true),
            (folder.clone(), Some(Transfer::Initialize))
        );
        assert_eq!(
            directory_plan(folder.clone(), false, false, false),
            (folder, None)
        );
        assert_eq!(
            directory_plan(PathBuf::from("D:\\"), false, false, true).1,
            None
        );
    }

    #[test]
    fn untrusted_policy_cannot_restore_or_export_but_can_request_an_anchored_reconnect() {
        let path = PathBuf::from(r"D:\history");
        for job in [Job::Merge, Job::Overwrite(path.clone()), Job::Export] {
            assert!(job.maintenance() && job.requires_trusted_policy());
        }
        for job in [Job::Transfer(Transfer::Load, path), Job::ResetDirectory] {
            assert!(job.maintenance() && !job.requires_trusted_policy());
        }
    }
}
