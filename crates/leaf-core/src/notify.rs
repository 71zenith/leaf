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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_with_durations_assigns_monotonic_ids_and_severity_durations() {
        let mut q = ToastQueue::default();
        let info = q.push_with_durations(NotifySeverity::Info, "i", "body1", 1000, 5000);
        let ok = q.push_with_durations(NotifySeverity::Ok, "o", "body2", 1000, 5000);
        let warn = q.push_with_durations(NotifySeverity::Warn, "w", "body3", 1000, 5000);
        let err = q.push_with_durations(NotifySeverity::Error, "e", "body4", 1000, 5000);

        assert_eq!([info.id, ok.id, warn.id, err.id], [1, 2, 3, 4]);
        assert_eq!(info.duration_ms, 1000);
        assert_eq!(ok.duration_ms, 1000);
        assert_eq!(warn.duration_ms, 5000);
        assert_eq!(err.duration_ms, 5000);
        assert_eq!(info.title, "i");
        assert_eq!(info.body, "body1");
        assert_eq!(q.items().len(), 4);
    }

    #[test]
    fn overflow_eviction_drops_oldest_past_max_items() {
        let mut q = ToastQueue::default();
        q.set_max_items(3);
        for i in 0..5 {
            q.push_with_durations(NotifySeverity::Info, format!("t{i}"), "", 100, 200);
        }
        let ids: Vec<u64> = q.items().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![3, 4, 5]);
    }

    #[test]
    fn set_max_items_prunes_existing_and_clamps_to_one() {
        let mut q = ToastQueue::default();
        for i in 0..4 {
            q.push_with_durations(NotifySeverity::Info, format!("t{i}"), "", 100, 200);
        }

        q.set_max_items(2);
        let ids: Vec<u64> = q.items().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![3, 4]);

        q.set_max_items(0);
        let ids: Vec<u64> = q.items().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![4]);

        q.push_with_durations(NotifySeverity::Error, "latest", "", 100, 200);
        let ids: Vec<u64> = q.items().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![5]);
    }

    #[test]
    fn dismiss_removes_matching_id_and_allows_clearing_all() {
        let mut q = ToastQueue::default();
        let a = q.push_with_durations(NotifySeverity::Info, "a", "", 100, 200);
        let b = q.push_with_durations(NotifySeverity::Warn, "b", "", 100, 200);
        let c = q.push_with_durations(NotifySeverity::Error, "c", "", 100, 200);

        assert!(q.dismiss(b.id));
        assert!(!q.dismiss(b.id));
        assert!(!q.dismiss(999));

        let ids: Vec<u64> = q.items().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![a.id, c.id]);

        assert!(q.dismiss(a.id));
        assert!(q.dismiss(c.id));
        assert!(q.items().is_empty());
    }
}
