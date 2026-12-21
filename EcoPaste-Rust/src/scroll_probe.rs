//! 显式的 --demo --bench-scroll 测试。只测实际窗口的重绘事件，不使用真实剪贴板记录。
use crate::{App, Layout, Msg};
use iced::{widget::operation, Task};
use std::time::Instant;

#[derive(Default)]
pub struct ScrollProbe {
    start: Option<Instant>,
    frames: usize,
}

impl App {
    pub fn probe_frame(&mut self, at: Instant) -> Task<Msg> {
        if !self.visible || self.loading {
            return Task::none();
        }
        if self.history.items.is_empty() {
            return iced::exit();
        }
        let Some(probe) = self.probe.as_mut() else {
            return Task::none();
        };
        if probe.frames == 0 {
            let sample: Vec<_> = self
                .history
                .items
                .iter()
                .filter(|item| item.kind == "text" && !item.is_sensitive)
                .cloned()
                .collect();
            if sample.is_empty() {
                return iced::exit();
            }
            self.history.items = sample
                .iter()
                .cycle()
                .take(10_000)
                .enumerate()
                .map(|(i, item)| {
                    let mut row = item.clone();
                    row.id = i as i64 + 1;
                    row
                })
                .collect();
            self.history.total = self.history.items.len();
            self.layout = Layout::new(&self.history.items, "", false);
        }
        // 预热后连续滚动 5 秒，排除万条样本构造、首次字体加载的成本。
        if probe.frames == 30 {
            probe.start = Some(at);
        }
        if let Some(start) = probe.start {
            let seconds = at.saturating_duration_since(start).as_secs_f64();
            if seconds >= 5.0 {
                let frames = probe.frames - 30;
                let report = serde_json::json!({
                    "rows": self.history.total, "seconds": seconds, "redraws": frames,
                    "redraws_per_second": frames as f64 / seconds,
                });
                crate::launch::emit_cli_stdout(&report.to_string());
                return iced::exit();
            }
        }
        probe.frames += 1;
        self.offset =
            (probe.frames as f32 * 32.0) % (self.layout.prefix_y[10_000] - self.viewport).max(1.0);
        operation::scroll_to(
            "history",
            operation::AbsoluteOffset {
                x: 0.0,
                y: self.offset,
            },
        )
    }
}
