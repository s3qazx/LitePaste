use litepaste_core::storage::{ClipGroup, ClipItem, Storage};

pub const CATEGORIES: &[&str] = &["全部类型", "文本", "图片", "文件"];
pub const PAGE_SIZE: usize = 120;

#[derive(Default)]
pub struct History {
    pub query: String,
    pub category: usize,
    pub favorites: bool,
    pub group: i64,
    pub source: String,
    pub items: Vec<ClipItem>,
    pub total: usize,
    pub selected: usize,
    pub groups: Vec<ClipGroup>,
}

impl History {
    /// 列表仅包含摘要，复制、预览和粘贴时按 ID 读取完整记录。
    pub fn current(&self) -> Option<&ClipItem> {
        self.items.get(self.selected)
    }

    pub fn step(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.items.len().saturating_sub(1));
    }

    pub fn cycle_group(&mut self, reverse: bool) {
        let current = if self.favorites {
            1
        } else {
            self.groups
                .iter()
                .position(|group| group.id == self.group)
                .map_or(0, |index| index + 2)
        };
        let count = self.groups.len() + 2;
        let next = (current + if reverse { count - 1 } else { 1 }) % count;
        self.favorites = next == 1;
        self.group = if next < 2 {
            0
        } else {
            self.groups[next - 2].id
        };
    }

    #[cfg(test)]
    pub fn refresh(&mut self, storage: &Storage, sort: &str, reset: bool) -> Result<(), String> {
        let limit = if reset {
            PAGE_SIZE
        } else {
            self.items.len().max(PAGE_SIZE)
        };
        self.load(storage, sort, reset, limit)
    }

    #[cfg(test)]
    pub fn more(&mut self, storage: &Storage, sort: &str) -> Result<(), String> {
        if self.items.len() >= self.total {
            return Ok(());
        }
        self.load(storage, sort, false, self.items.len() + PAGE_SIZE)
    }

    pub fn load(
        &mut self,
        storage: &Storage,
        sort: &str,
        reset: bool,
        limit: usize,
    ) -> Result<(), String> {
        let groups = storage.list_groups()?;
        let group = if groups.iter().any(|g| g.id == self.group) {
            self.group
        } else {
            0
        };
        let category = match self.category {
            1 => "text",
            2 => "image",
            3 => "files",
            _ => "",
        };
        // 整段重查，避免翻页期间新记录插入或置顶导致重复和遗漏。
        let query = |limit| {
            storage.query_filtered(
                if self.favorites { "favorite" } else { "all" },
                category,
                group,
                sort,
                &self.source,
                &self.query,
                limit,
            )
        };
        let (mut items, mut total) = query(limit)?;
        let mut selected = 0;
        if let Some(previous) = self.current().filter(|_| !reset) {
            let mut index = items.iter().position(|item| item.id == previous.id);
            if index.is_none() && total > limit && total > self.total {
                // 刚好选在页尾时，新采集的记录可能将原选中项挤到下一页。
                (items, total) = query(limit + (total - self.total))?;
                index = items.iter().position(|item| item.id == previous.id);
            }
            selected = index.unwrap_or_else(|| self.selected.min(items.len().saturating_sub(1)));
        }
        self.group = group;
        self.groups = groups;
        self.items = items;
        self.total = total;
        self.selected = selected;
        Ok(())
    }
}

/// 仅从 --demo 调用，使用启动器提供的隔离数据库。
pub fn seed_demo(storage: &Storage) -> Result<(), String> {
    if storage.total_count() > 0 || !storage.list_groups()?.is_empty() {
        return Ok(());
    }
    let dev = storage.create_group("开发")?;
    let travel = storage.create_group("旅行")?;
    let text = |content: &str, app: &str, group| -> Result<i64, String> {
        let id = storage.upsert_text(content, app)?;
        storage.set_item_group(id, group)?;
        Ok(id)
    };
    text("拍照时留一点天空，等海鸥飞进画面。", "Obsidian", travel)?;
    text("cargo test --workspace --locked", "终端", dev)?;
    text("hello@example.com", "Outlook", 0)?;
    let recipe = text(
        "手冲咖啡配方\n15 克豆子，225 毫升水，水温 92 ℃。",
        "备忘录",
        0,
    )?;
    storage.toggle_pin(recipe)?;
    let files = storage.upsert_files(
        &["海边散步计划.pdf".into(), "潮汐表.xlsx".into()],
        "资源管理器",
    )?;
    storage.set_item_group(files, travel)?;
    text(
        "let colors = [\"海盐蓝\", \"落日橙\", \"松石绿\"];",
        "VS Code",
        dev,
    )?;
    text("#5E5CE6", "Figma", dev)?;
    let book = text("https://doc.rust-lang.org/book/", "Edge", dev)?;
    storage.toggle_pin(book)?;
    let sunrise = demo_sunrise();
    let (photo, _, _) = storage.upsert_image(
        sunrise.as_raw(),
        None,
        sunrise.width(),
        sunrise.height(),
        "截图工具",
    )?;
    storage.set_item_group(photo, travel)?;
    let trip = text("周六去海边看日出，五点半在地铁站见。", "微信", travel)?;
    storage.toggle_top_pin(trip)?;
    Ok(())
}

fn demo_sunrise() -> image::RgbaImage {
    image::RgbaImage::from_fn(480, 180, |x, y| {
        let x = x as f32;
        let y = y as f32;
        let color = if y > 162.0 + 13.0 * (x / 49.0).sin() - 0.18 * (x - 305.0).max(0.0) {
            [20, 57, 84]
        } else if y > 112.0 {
            let ripple = (y * 2.3 + (x * 0.14).sin()).cos();
            if ripple > 0.0 && (x - 320.0 + 10.0 * ripple).abs() < 22.0 * ripple {
                [255, 207, 148]
            } else {
                [
                    62,
                    (173.0 - (y - 112.0)) as u8,
                    (188.0 + 8.0 * ripple) as u8,
                ]
            }
        } else if y > 78.0 + x * 0.15 + (x / 28.0).sin() * 15.0 {
            [49, 90, 128]
        } else if y > 95.0 + 15.0 * (x / 45.0).sin() {
            [125, 137, 173]
        } else if (x - 320.0).powi(2) + (y - 64.0).powi(2) < 27.0 * 27.0 {
            [255, 246, 212]
        } else {
            [
                (126.0 + y * 1.52) as u8,
                (144.0 + y * 0.43) as u8,
                (217.0 - y * 0.65) as u8,
            ]
        };
        image::Rgba([color[0], color[1], color[2], 255])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_storage(test: impl FnOnce(&Storage)) {
        let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        std::fs::create_dir_all(&target).unwrap();
        let root = target.join(format!(
            "history-test-{}-{:?}-{}",
            std::process::id(),
            std::thread::current().id(),
            chrono::Local::now().timestamp_nanos_opt().unwrap()
        ));
        std::fs::create_dir(&root).unwrap();
        let storage = Storage::open_at(root.join("data")).unwrap();
        test(&storage);
        drop(storage);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn combines_query_source_category_favorites_and_groups() {
        with_storage(|storage| {
            let id = storage.upsert_text("周末计划", "笔记").unwrap();
            storage.update_note(id, "海边").unwrap();
            storage.toggle_pin(id).unwrap();
            let group = storage.create_group("旅行").unwrap();
            storage.set_item_group(id, group).unwrap();
            storage.upsert_text("海边骑行", "浏览器").unwrap();
            storage
                .upsert_files(&["路线.pdf".into()], "文件夹")
                .unwrap();
            storage
                .upsert_image(&[0, 0, 0, 255], None, 1, 1, "截图")
                .unwrap();
            let mut history = History {
                query: "海边".into(),
                category: 1,
                ..History::default()
            };
            history.refresh(storage, "updated", true).unwrap();
            assert_eq!(history.total, 2);
            history.source = "笔记".into();
            history.refresh(storage, "updated", true).unwrap();
            assert_eq!(history.total, 1);
            assert_eq!(history.current().unwrap().id, id);
            history.source.clear();
            history.cycle_group(false);
            history.refresh(storage, "updated", true).unwrap();
            assert!(history.favorites);
            assert_eq!(history.total, 1);
            history.cycle_group(false);
            history.refresh(storage, "updated", true).unwrap();
            assert_eq!(history.group, group);
            assert!(!history.favorites);
            assert_eq!(history.current().unwrap().group_name, "旅行");
            storage.delete_group(group).unwrap();
            history.refresh(storage, "updated", false).unwrap();
            assert_eq!(history.group, 0);
            assert_eq!(history.total, 2);
            history.query.clear();
            for (category, kind) in [(2, "image"), (3, "files")] {
                history.category = category;
                history.refresh(storage, "created", true).unwrap();
                assert_eq!(history.total, 1);
                assert_eq!(history.current().unwrap().kind, kind);
            }
        });
    }

    #[test]
    fn pagination_and_live_updates_preserve_selection_until_deleted() {
        with_storage(|storage| {
            let mut history = History::default();
            history.step(-1);
            assert!(history.current().is_none());
            for index in 0..=PAGE_SIZE {
                storage
                    .upsert_text(&format!("第 {index} 条"), "编辑器")
                    .unwrap();
            }
            history.refresh(storage, "created", true).unwrap();
            assert_eq!(history.total, PAGE_SIZE + 1);
            assert_eq!(history.items.len(), PAGE_SIZE);
            history.step(isize::MAX);
            let id = history.current().unwrap().id;
            storage.upsert_text("新消息", "聊天").unwrap();
            history.refresh(storage, "created", false).unwrap();
            assert_eq!(history.current().unwrap().id, id);
            history.more(storage, "created").unwrap();
            assert_eq!(history.items.len(), PAGE_SIZE + 2);
            assert_eq!(history.current().unwrap().id, id);
            let neighbor = history.items.last().unwrap().id;
            storage.soft_delete(id).unwrap();
            history.refresh(storage, "created", false).unwrap();
            assert_eq!(history.current().unwrap().id, neighbor);
            storage.soft_delete(neighbor).unwrap();
            history.refresh(storage, "created", false).unwrap();
            assert_eq!(history.selected, history.total - 1);
            history.refresh(storage, "created", true).unwrap();
            assert_eq!(history.selected, 0);
            history.query = "没有匹配".into();
            history.refresh(storage, "created", false).unwrap();
            assert_eq!(history.total, 0);
            assert!(history.current().is_none());
        });
    }

    #[test]
    fn demo_is_idempotent_and_groups_wrap_in_both_directions() {
        with_storage(|storage| {
            seed_demo(storage).unwrap();
            seed_demo(storage).unwrap();
            let mut history = History::default();
            history.refresh(storage, "updated", true).unwrap();
            assert_eq!(history.total, 10);
            let photo = history
                .items
                .iter()
                .find(|item| item.kind == "image")
                .unwrap();
            assert!(std::path::Path::new(&photo.thumb_path).is_file());
            history.cycle_group(true);
            assert_eq!(history.group, history.groups.last().unwrap().id);
            history.cycle_group(false);
            assert_eq!(history.group, 0);
            assert!(!history.favorites);
        });
    }
}
