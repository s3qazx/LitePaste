impl App {
    pub fn listen(&mut self) -> Task<Msg> {
        use litepaste_core::{shortcuts, win_hooks::WinEvent};
        if self.protected {
            hooks::set_capture_paused(true);
        }
        let tx = bus().0.clone();
        let notify = tx.clone();
        let ocr = service::start_ocr(
            self.storage.clone(),
            &self.cfg,
            move |generation, id, result| {
                let _ = notify.unbounded_send(Msg::OcrFinished(generation, id, result));
            },
            |s| emit(Msg::OcrReport(s)),
        );
        self.ocr = Some(ocr.clone());
        let storage = self.storage.clone();
        let protected = self.safe_mode;
        if !protected {
            let notify = tx.clone();
            storage.spawn_phase_b_worker(move |_, _| {
                let _ = notify.unbounded_send(Msg::Refresh(Ok(())));
            });
        }
        shortcuts::sync_active_panel_hooks(&self.cfg.panel_shortcuts);
        hooks::start_win_service(move |event| {
            let msg = match event {
                WinEvent::ClipboardChanged | WinEvent::PruneHistory
                    if protected || hooks::is_capture_paused() =>
                {
                    return
                }
                WinEvent::ClipboardChanged => {
                    match service::capture(&storage, &storage.load_settings(), &ocr) {
                        Ok(false) => return,
                        r => Msg::Refresh(r.map(|_| ())),
                    }
                }
                WinEvent::PruneHistory => {
                    let s = storage.load_settings();
                    Msg::Refresh(
                        storage
                            .prune_history(s.max_history, s.retention_days)
                            .and_then(|_| storage.purge_expired_deleted(300_000, 200).map(|_| ())),
                    )
                }
                WinEvent::TogglePopup {
                    prev_hwnd,
                    cursor_x,
                    cursor_y,
                } => Msg::Wake(prev_hwnd, (cursor_x, cursor_y), true),
                WinEvent::WakeShow {
                    prev_hwnd,
                    cursor_x,
                    cursor_y,
                } => Msg::Wake(prev_hwnd, (cursor_x, cursor_y), false),
                WinEvent::OpenSettings { .. } => Msg::Open(Page::Settings),
                WinEvent::OpenAbout { .. } => Msg::Open(Page::About),
                WinEvent::ClearUnpinned => Msg::Open(Page::Clear),
                WinEvent::ImportEcoPaste => Msg::Open(Page::Import),
                WinEvent::FocusLost => Msg::Blur,
                WinEvent::ControlChanged(down) => Msg::ControlChanged(down),
                WinEvent::ExitRequested => Msg::Exit,
                WinEvent::CapturePausedChanged(paused) => Msg::Paused(paused),
                WinEvent::SystemThemeChanged(_) => Msg::Redraw,
                WinEvent::Navigate(key) => {
                    Msg::Navigate(key & 255, key & 256 != 0, key & 512 != 0, key & 1024 != 0)
                }
                WinEvent::RecordHotkey(v) => Msg::Prefs(crate::preferences::PrefsMsg::Recorded(v)),
                WinEvent::DismissTooltip => return,
                WinEvent::AutostartChanged(on) => {
                    Msg::Prefs(crate::preferences::PrefsMsg::Autostart(on))
                }
                WinEvent::SessionLocked => Msg::Locked,
                WinEvent::PopupIdle => Msg::Idle,
            };
            let _ = tx.unbounded_send(msg);
        });
        let s = &self.cfg;
        if let Err(err) = hooks::apply_global_hotkeys_best_effort(
            &s.wake_hotkey,
            &s.settings_hotkey,
            &s.pause_hotkey,
        ) {
            self.status = err;
        }
        Task::none()
    }
}

use crate::{service, App, Msg, Page};
use iced::{futures::channel::mpsc, Subscription, Task};
use litepaste_core::win_hooks as hooks;
use std::sync::{Mutex, OnceLock};

// 事件可早于窗口和订阅到达。所有后台线程共享同一入口，UI 生命周期内只取一次接收端。
type Bus = (
    mpsc::UnboundedSender<Msg>,
    Mutex<Option<mpsc::UnboundedReceiver<Msg>>>,
);

fn bus() -> &'static Bus {
    static BRIDGE: OnceLock<Bus> = OnceLock::new();
    BRIDGE.get_or_init(|| {
        let (tx, rx) = mpsc::unbounded();
        (tx, Mutex::new(Some(rx)))
    })
}

pub fn emit(msg: Msg) {
    let _ = bus().0.unbounded_send(msg);
}

pub fn subscription() -> Subscription<Msg> {
    Subscription::run(|| bus().1.lock().unwrap().take().expect("重复注册事件桥"))
}
