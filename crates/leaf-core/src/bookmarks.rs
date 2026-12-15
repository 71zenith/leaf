use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct BookmarkEntry {
    /// `Some(canonical_path)` for local per-document marks (`a-z`), `None` for cross-buffer marks (`A-Z`, `0-9`).
    pub scope_path: Option<PathBuf>,
    pub register: char,
    pub target_path: PathBuf,
    pub title: String,
    pub label: String,
    pub page: u32,
    pub norm_y: f32,
    pub norm_x: f32,
    pub updated_at: i64,
}

impl BookmarkEntry {
    pub fn is_local(&self) -> bool {
        self.scope_path.is_some()
    }
}

pub fn is_valid_mark_register(ch: char) -> bool {
    ch.is_ascii_lowercase() || ch.is_ascii_uppercase() || ch.is_ascii_digit()
}

pub fn is_local_register(ch: char) -> bool {
    ch.is_ascii_lowercase()
}

/// In-memory index of local (`a-z`) and cross-buffer (`A-Z`, `0-9`) bookmarks,
/// hydrated from SQLite at startup and updated synchronously alongside SQLite writes.
#[derive(Debug, Default)]
pub struct BookmarkStore {
    local: BTreeMap<(PathBuf, char), BookmarkEntry>,
    global: BTreeMap<char, BookmarkEntry>,
}

impl BookmarkStore {
    /// Drop every mark scoped to or targeting `path` (used when a
    /// library item is deleted so its marks don't resurrect).
    pub fn purge_path(&mut self, path: &Path) {
        self.local.retain(|(scope, _), _| scope != path);
        self.global.retain(|_, entry| entry.target_path != path);
    }

    pub fn load_all(&mut self, entries: Vec<BookmarkEntry>) {
        self.local.clear();
        self.global.clear();
        for entry in entries {
            self.insert(entry);
        }
    }

    pub fn insert(&mut self, entry: BookmarkEntry) {
        if let Some(scope) = &entry.scope_path {
            self.local.insert((scope.clone(), entry.register), entry);
        } else {
            self.global.insert(entry.register, entry);
        }
    }

    pub fn get_local(&self, doc_path: &Path, register: char) -> Option<&BookmarkEntry> {
        self.local.get(&(doc_path.to_path_buf(), register))
    }

    pub fn get_global(&self, register: char) -> Option<&BookmarkEntry> {
        self.global.get(&register)
    }

    pub fn get_for_doc(&self, doc_path: Option<&Path>, register: char) -> Option<&BookmarkEntry> {
        if is_local_register(register) {
            doc_path.and_then(|p| self.get_local(p, register))
        } else {
            self.get_global(register)
        }
    }

    pub fn remove_local(&mut self, doc_path: &Path, register: char) -> Option<BookmarkEntry> {
        self.local.remove(&(doc_path.to_path_buf(), register))
    }

    pub fn remove_global(&mut self, register: char) -> Option<BookmarkEntry> {
        self.global.remove(&register)
    }

    /// Ordered entries for the Bookmarks picker: active document's local marks first (`a..z`),
    /// followed by global cross-buffer marks (`0..9`, `A..Z`).
    pub fn list_for_picker(&self, active_doc_path: Option<&Path>) -> Vec<BookmarkEntry> {
        let mut out = Vec::new();
        if let Some(path) = active_doc_path {
            for ((scope, _reg), entry) in &self.local {
                if scope == path {
                    out.push(entry.clone());
                }
            }
        }
        for entry in self.global.values() {
            out.push(entry.clone());
        }
        out
    }
}
