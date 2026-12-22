use std::sync::{Arc, LazyLock, Mutex, atomic::{AtomicBool, Ordering}};

pub static HEAVY_LOCK: Mutex<()> = Mutex::new(());
pub static PAUSE: LazyLock<Arc<PauseState>> = LazyLock::new(Arc::default);

#[derive(Default)]
pub struct PauseState {
    pub capture_paused: AtomicBool,
    pub maintenance_paused: AtomicBool,
}

impl PauseState {
    pub fn is_maintenance_paused(&self) -> bool {
        self.maintenance_paused.load(Ordering::Acquire)
    }

    pub fn is_capture_paused(&self) -> bool {
        self.capture_paused.load(Ordering::Acquire) || self.is_maintenance_paused()
    }
}
