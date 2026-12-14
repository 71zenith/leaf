use crate::buffer::PageLink;
use crate::pane::PaneId;

const HINT_ALPHABET: &[u8] = b"asdfghjklweruiop";

#[derive(Debug, Clone)]
pub struct LinkHintItem {
    pub label: String,
    pub link: PageLink,
    /// Visual anchor inside the active pane `[x, y, w, h]` computed when entering hint mode.
    pub pane_rect: [f32; 4],
}

#[derive(Debug, Clone)]
pub struct LinkHintState {
    pub pane_id: PaneId,
    pub peek_only: bool,
    pub typed: String,
    pub items: Vec<LinkHintItem>,
}

impl LinkHintState {
    pub fn matching_items(&self) -> impl Iterator<Item = &LinkHintItem> {
        self.items
            .iter()
            .filter(move |item| item.label.starts_with(&self.typed))
    }

    pub fn has_prefix(&self, prefix: &str) -> bool {
        self.items.iter().any(|item| item.label.starts_with(prefix))
    }

    pub fn exact_match(&self, label: &str) -> Option<&LinkHintItem> {
        self.items.iter().find(|item| item.label == label)
    }
}

/// Generate compact, prefix-free home-row hint labels (`a, s, d, f, ...` or `aa, as, ...`).
pub fn generate_hint_labels(count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let base = HINT_ALPHABET.len();
    let mut width = 1usize;
    let mut cap = base;
    while cap < count {
        width += 1;
        cap *= base;
    }

    let mut labels = Vec::with_capacity(count);
    for idx in 0..count {
        let mut n = idx;
        let mut buf = vec![b'a'; width];
        for pos in (0..width).rev() {
            buf[pos] = HINT_ALPHABET[n % base];
            n /= base;
        }
        labels.push(String::from_utf8(buf).expect("ASCII hint label"));
    }
    labels
}
