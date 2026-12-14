use crate::engine::NotifySeverity;

#[derive(Debug, Clone)]
pub struct ToastItem {
    pub id: u64,
    pub severity: NotifySeverity,
    pub title: String,
    pub body: String,
    pub duration_ms: u64,
}

#[derive(Debug, Default)]
pub struct ToastQueue {
    next_id: u64,
    items: Vec<ToastItem>,
}

impl ToastQueue {
    pub fn push(
        &mut self,
        severity: NotifySeverity,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> ToastItem {
        self.next_id += 1;
        let duration_ms = match severity {
            NotifySeverity::Info | NotifySeverity::Ok => 3500,
            NotifySeverity::Warn | NotifySeverity::Error => 5000,
        };
        let item = ToastItem {
            id: self.next_id,
            severity,
            title: title.into(),
            body: body.into(),
            duration_ms,
        };
        self.items.push(item.clone());
        if self.items.len() > 5 {
            self.items.remove(0);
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
