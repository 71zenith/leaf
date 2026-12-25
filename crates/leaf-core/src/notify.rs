use crate::engine::NotifySeverity;

#[derive(Debug, Clone)]
pub struct ToastItem {
    pub id: u64,
    pub severity: NotifySeverity,
    pub title: String,
    pub body: String,
    pub duration_ms: u64,
}

#[derive(Debug)]
pub struct ToastQueue {
    next_id: u64,
    items: Vec<ToastItem>,
    max_items: usize,
}

impl Default for ToastQueue {
    fn default() -> Self {
        Self {
            next_id: 0,
            items: Vec::new(),
            max_items: crate::config::constants::TOAST_MAX_ITEMS,
        }
    }
}

impl ToastQueue {
    /// Cap on retained notifications (`[general] toast_max_items`).
    pub fn set_max_items(&mut self, cap: usize) {
        self.max_items = cap.max(1);
        while self.items.len() > self.max_items {
            self.items.remove(0);
        }
    }
}

impl ToastQueue {
    pub fn push_with_durations(
        &mut self,
        severity: NotifySeverity,
        title: impl Into<String>,
        body: impl Into<String>,
        info_duration_ms: u64,
        error_duration_ms: u64,
    ) -> ToastItem {
        self.next_id += 1;
        let duration_ms = match severity {
            NotifySeverity::Info | NotifySeverity::Ok => info_duration_ms,
            NotifySeverity::Warn | NotifySeverity::Error => error_duration_ms,
        };
        let item = ToastItem {
            id: self.next_id,
            severity,
            title: title.into(),
            body: body.into(),
            duration_ms,
        };
        self.items.push(item.clone());
        while self.items.len() > self.max_items.max(1) {
            let evicted = self.items.remove(0);
            tracing::debug!(
                evicted_id = evicted.id,
                max_items = self.max_items,
                remaining = self.items.len(),
                "evicted oldest toast past max_items"
            );
        }
        item
    }

    pub fn dismiss(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|t| t.id != id);
        self.items.len() != before
    }

    pub fn items(&self) -> &[ToastItem] {
        &self.items
    }
}
