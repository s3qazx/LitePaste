//! LitePaste 核心库：与 UI 框架无关的存储、剪贴板采集、OCR、备份、更新与 Win32 平台能力。
//!
//! 前端（`iced` 多窗口守护进程）只通过本 crate 的公开 API 访问业务数据与系统能力。

pub mod backup;
pub mod clipboard;
pub mod content;
pub mod diagnostics;
pub mod drag_out;
pub mod fs_guard;
pub mod icon;
pub mod ocr;
pub mod runtime_state;
pub mod secrets;
pub mod shortcuts;
pub mod sound;
pub mod storage;
pub mod updater;
pub mod view_model;
pub mod win_hooks;
