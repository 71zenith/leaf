use crate::buffer::BufferId;

const MAX_JUMPLIST_ENTRIES: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub enum JumpTarget {
    Document {
        buffer_id: BufferId,
        page: u32,
        epub_uri: Option<String>,
        norm_y: f32,
        norm_x: f32,
    },
    Library {
        item_key: String,
        scroll_y: f32,
    },
}

impl JumpTarget {
    pub fn document(
        buffer_id: BufferId,
        page: u32,
        epub_uri: Option<String>,
        norm_y: f32,
        norm_x: f32,
    ) -> Self {
        Self::Document {
            buffer_id,
            page,
            epub_uri,
            norm_y,
            norm_x,
        }
    }

    pub fn library(item_key: impl Into<String>, scroll_y: f32) -> Self {
        Self::Library {
            item_key: item_key.into(),
            scroll_y,
        }
    }

    fn same_location(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Document {
                    buffer_id: b1,
                    page: p1,
                    epub_uri: u1,
                    norm_y: y1,
                    norm_x: x1,
                },
                Self::Document {
                    buffer_id: b2,
                    page: p2,
                    epub_uri: u2,
                    norm_y: y2,
                    norm_x: x2,
                },
            ) => {
                b1 == b2 && p1 == p2 && u1 == u2 && (y1 - y2).abs() < 0.02 && (x1 - x2).abs() < 0.02
            }
            (
                Self::Library {
                    item_key: k1,
                    scroll_y: s1,
                },
                Self::Library {
                    item_key: k2,
                    scroll_y: s2,
                },
            ) => k1 == k2 && (s1 - s2).abs() < 1.0,
            _ => false,
        }
    }
}

/// Per-pane jump list ported from `zathura/jumplist.c`: forward truncation,
/// deduplication, max-200 cap, and `C-o` head-push so `C-i` returns cleanly.
#[derive(Debug, Clone, Default)]
pub struct JumpList {
    entries: Vec<JumpTarget>,
    /// Cursor points to the current entry, or `entries.len()` when at head (beyond last jump).
    cursor: usize,
}

impl JumpList {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            cursor: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[JumpTarget] {
        &self.entries
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Record an origin position before jumping to a new destination.
    /// Truncates any forward history after `cursor`.
    pub fn push(&mut self, entry: JumpTarget) {
        if self.cursor < self.entries.len() {
            let truncated = self.entries.len() - self.cursor;
            self.entries.truncate(self.cursor);
            tracing::trace!(
                truncated,
                cursor = self.cursor,
                "jumplist truncated forward history"
            );
        }

        if let Some(last) = self.entries.last()
            && last.same_location(&entry)
        {
            self.cursor = self.entries.len();
            return;
        }

        self.entries.push(entry);
        if self.entries.len() > MAX_JUMPLIST_ENTRIES {
            let overflow = self.entries.len() - MAX_JUMPLIST_ENTRIES;
            self.entries.drain(0..overflow);
            tracing::trace!(
                overflow,
                cap = MAX_JUMPLIST_ENTRIES,
                "jumplist evicted overflow entries"
            );
        }
        self.cursor = self.entries.len();
    }

    /// `C-o`: Jump backward. If currently at head (`cursor == entries.len()`),
    /// saves `current_pos` at head first so `C-i` can return cleanly.
    pub fn jump_back(&mut self, current_pos: JumpTarget) -> Option<JumpTarget> {
        if self.entries.is_empty() {
            return None;
        }
        let saved_cursor = self.cursor;

        if self.cursor >= self.entries.len() {
            let last_same = self
                .entries
                .last()
                .is_some_and(|e| e.same_location(&current_pos));
            if !last_same {
                self.entries.push(current_pos);
                if self.entries.len() > MAX_JUMPLIST_ENTRIES {
                    let overflow = self.entries.len() - MAX_JUMPLIST_ENTRIES;
                    self.entries.drain(0..overflow);
                    tracing::trace!(
                        overflow,
                        cap = MAX_JUMPLIST_ENTRIES,
                        "jumplist evicted overflow entries on jump_back"
                    );
                }
                self.cursor = self.entries.len().saturating_sub(1);
            } else {
                self.cursor = self.entries.len().saturating_sub(1);
            }
        }

        if self.cursor == 0 {
            // The sole-entry same-location case moved the cursor to 0 above;
            // restore it so a later push does not truncate the entry.
            self.cursor = saved_cursor;
            return None;
        }
        self.cursor -= 1;
        tracing::trace!(
            cursor = self.cursor,
            len = self.entries.len(),
            "jumplist stepped back"
        );
        self.entries.get(self.cursor).cloned()
    }

    /// `C-i`: Jump forward.
    pub fn jump_forward(&mut self) -> Option<JumpTarget> {
        if self.entries.is_empty() || self.cursor + 1 >= self.entries.len() {
            return None;
        }
        self.cursor += 1;
        tracing::trace!(
            cursor = self.cursor,
            len = self.entries.len(),
            "jumplist stepped forward"
        );
        self.entries.get(self.cursor).cloned()
    }

    pub fn remove_buffer(&mut self, buffer_id: BufferId) {
        let before = self.entries.len();
        let mut new_entries = Vec::with_capacity(before);
        let mut new_cursor = 0usize;
        for (i, entry) in self.entries.iter().enumerate() {
            let keep = match entry {
                JumpTarget::Document { buffer_id: b, .. } => *b != buffer_id,
                JumpTarget::Library { .. } => true,
            };
            if keep {
                if i < self.cursor {
                    new_cursor += 1;
                }
                new_entries.push(entry.clone());
            }
        }
        self.entries = new_entries;
        self.cursor = new_cursor.min(self.entries.len());
        let removed = before - self.entries.len();
        if removed > 0 {
            tracing::trace!(
                buffer_id = ?buffer_id,
                removed,
                remaining = self.entries.len(),
                cursor = self.cursor,
                "jumplist removed buffer entries"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_buffers() -> (BufferId, BufferId) {
        let mut slots: slotmap::SlotMap<BufferId, ()> = slotmap::SlotMap::with_key();
        (slots.insert(()), slots.insert(()))
    }

    #[test]
    fn same_location_checks_epub_uri_norm_x_and_library_scroll() {
        let (b1, b2) = two_buffers();
        let base = JumpTarget::document(b1, 3, Some("ch1.xhtml#s".into()), 0.5, 0.5);
        let same = JumpTarget::document(b1, 3, Some("ch1.xhtml#s".into()), 0.51, 0.51);
        assert!(base.same_location(&same));

        let other_uri = JumpTarget::document(b1, 3, Some("ch2.xhtml#s".into()), 0.5, 0.5);
        assert!(!base.same_location(&other_uri));

        let other_x = JumpTarget::document(b1, 3, Some("ch1.xhtml#s".into()), 0.5, 0.55);
        assert!(!base.same_location(&other_x));

        let other_buffer = JumpTarget::document(b2, 3, Some("ch1.xhtml#s".into()), 0.5, 0.5);
        assert!(!base.same_location(&other_buffer));

        let library_target = JumpTarget::library("item", 100.0);
        assert!(library_target.same_location(&JumpTarget::library("item", 100.5)));
        assert!(!library_target.same_location(&JumpTarget::library("item", 110.0)));
    }

    #[test]
    fn jump_back_sole_same_entry_restores_cursor() {
        let (b1, _) = two_buffers();
        let entry = JumpTarget::document(b1, 0, None, 0.0, 0.0);
        let mut list = JumpList::new();
        list.push(entry.clone());
        assert_eq!(list.cursor(), 1);

        assert_eq!(list.jump_back(entry.clone()), None);
        // Cursor restored to head, sole entry intact for later truncation.
        assert_eq!(list.cursor(), 1);
        assert_eq!(list.len(), 1);

        let next = JumpTarget::document(b1, 4, None, 0.25, 0.0);
        list.push(next);
        assert_eq!(list.len(), 2);
        assert_eq!(list.entries()[0], entry);
    }
}
