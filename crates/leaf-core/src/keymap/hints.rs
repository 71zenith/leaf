use crate::buffer::PageLink;
use crate::config::GeneralConfig;
use crate::pane::PaneId;

#[derive(Debug, Clone)]
pub struct LinkHintItem {
    pub label: String,
    /// Buffer revision the hints were captured against; activation
    /// re-checks it so a reload can't apply stale rects to new content.
    pub version: crate::buffer::BufferVersion,
    pub link: PageLink,
    /// Visual anchor inside the active pane `[x, y, w, h]` computed when entering hint mode.
    pub pane_rect: [f32; 4],
    /// Some when this hint targets an image (link is synthetic).
    pub image_rect: Option<[f32; 4]>,
    /// Some when this hint targets a library item (`f` in Library mode).
    pub library_key: Option<String>,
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
pub fn generate_hint_labels_with_alphabet(count: usize, alphabet: &str) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let chars: Vec<char> = {
        let mut seen = Vec::new();
        for ch in alphabet.chars() {
            if !ch.is_whitespace() && !seen.contains(&ch) {
                seen.push(ch);
            }
        }
        if seen.len() < 2 {
            // Degenerate alphabet: fall back to deduped `[general] hint_chars`.
            tracing::warn!(
                alphabet,
                "degenerate hint_chars alphabet (< 2 unique non-whitespace chars); falling back to default"
            );
            let mut fallback = Vec::new();
            for ch in GeneralConfig::default().hint_chars.chars() {
                if !ch.is_whitespace() && !fallback.contains(&ch) {
                    fallback.push(ch);
                }
            }
            if fallback.len() >= 2 {
                fallback
            } else {
                vec!['a', 's', 'd', 'f']
            }
        } else {
            seen
        }
    };
    let base = chars.len();
    let mut width = 1usize;
    let mut cap = base;
    while cap < count {
        width += 1;
        cap = cap.saturating_mul(base);
        if cap == usize::MAX {
            break;
        }
    }

    let mut labels = Vec::with_capacity(count);
    for idx in 0..count {
        let mut n = idx;
        let mut label_chars = vec![chars[0]; width];
        for pos in (0..width).rev() {
            label_chars[pos] = chars[n % base];
            n /= base;
        }
        labels.push(label_chars.into_iter().collect());
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degenerate_and_multibyte_hint_alphabets_do_not_panic() {
        assert_eq!(generate_hint_labels_with_alphabet(4, "").len(), 4);
        assert_eq!(generate_hint_labels_with_alphabet(4, "a").len(), 4);
        let labels = generate_hint_labels_with_alphabet(4, "αβ");
        assert_eq!(labels.len(), 4);
        assert!(labels.iter().all(|l| l.chars().count() == 2));
    }
}
