use crate::buffer::BufferId;

pub const MAX_JUMPLIST_ENTRIES: usize = 200;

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

pub type JumpEntry = JumpTarget;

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
                    norm_y: y1,
                    ..
                },
                Self::Document {
                    buffer_id: b2,
                    page: p2,
                    norm_y: y2,
                    ..
                },
            ) => b1 == b2 && p1 == p2 && (y1 - y2).abs() < 0.02,
            (
                Self::Library { item_key: k1, .. },
                Self::Library { item_key: k2, .. },
            ) => k1 == k2,
            _ => false,
        }
    }
}

/// Per-pane jump list ported from `zathura/jumplist.c` with forward truncation,
/// deduplication, max-200 cap, and `C-o` head-push so `C-i` returns cleanly.
#[derive(Debug, Clone, Default)]
pub struct JumpList {
    entries: Vec<JumpEntry>,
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

    pub fn entries(&self) -> &[JumpEntry] {
        &self.entries
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Record an origin position before jumping to a new destination.
    /// Truncates any forward history after `cursor`.
    pub fn push(&mut self, entry: JumpEntry) {
        if self.cursor < self.entries.len() {
            self.entries.truncate(self.cursor);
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
        }
        self.cursor = self.entries.len();
    }

    /// `C-o`: Jump backward. If currently at head (`cursor == entries.len()`),
    /// saves `current_pos` at head first so `C-i` can return cleanly.
    pub fn jump_back(&mut self, current_pos: JumpEntry) -> Option<JumpEntry> {
        if self.entries.is_empty() {
            return None;
        }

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
                }
                self.cursor = self.entries.len().saturating_sub(1);
            } else {
                self.cursor = self.entries.len().saturating_sub(1);
            }
        }

        if self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        self.entries.get(self.cursor).cloned()
    }

    /// `C-i`: Jump forward.
    pub fn jump_forward(&mut self) -> Option<JumpEntry> {
        if self.entries.is_empty() || self.cursor + 1 >= self.entries.len() {
            return None;
        }
        self.cursor += 1;
        self.entries.get(self.cursor).cloned()
    }

    pub fn remove_buffer(&mut self, buffer_id: BufferId) {
        let mut new_entries = Vec::with_capacity(self.entries.len());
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
    }
}
