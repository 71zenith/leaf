use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct BookmarkEntry {
    /// `Some(canonical_path)` for local per-document marks (`a-z`), `None` for
    /// cross-buffer marks (`A-Z`, `0-9`).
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

/// In-memory index of local (`a-z`) and global (`A-Z`, `0-9`) marks, kept in sync with SQLite.
#[derive(Debug, Default)]
pub struct BookmarkStore {
    local: BTreeMap<(PathBuf, char), BookmarkEntry>,
    global: BTreeMap<char, BookmarkEntry>,
}

impl BookmarkStore {
    /// Drop marks scoped to or targeting `path` so deleted library items don't resurrect them.
    pub fn purge_path(&mut self, path: &Path) {
        let local_before = self.local.len();
        let global_before = self.global.len();
        self.local.retain(|(scope, _), _| scope != path);
        self.global.retain(|_, entry| entry.target_path != path);
        tracing::debug!(
            path = %path.display(),
            removed_local = local_before - self.local.len(),
            removed_global = global_before - self.global.len(),
            "purged bookmarks for path"
        );
    }

    pub fn load_all(&mut self, entries: Vec<BookmarkEntry>) {
        self.local.clear();
        self.global.clear();
        let count = entries.len();
        for entry in entries {
            self.insert(entry);
        }
        tracing::debug!(
            count,
            local_count = self.local.len(),
            global_count = self.global.len(),
            "loaded bookmarks"
        );
    }

    pub fn insert(&mut self, entry: BookmarkEntry) {
        tracing::trace!(
            register = %entry.register,
            is_local = entry.is_local(),
            page = entry.page,
            "stored bookmark"
        );
        if let Some(scope) = &entry.scope_path {
            self.local.insert((scope.clone(), entry.register), entry);
        } else {
            self.global.insert(entry.register, entry);
        }
    }

    fn get_local(&self, doc_path: &Path, register: char) -> Option<&BookmarkEntry> {
        self.local.get(&(doc_path.to_path_buf(), register))
    }

    fn get_global(&self, register: char) -> Option<&BookmarkEntry> {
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
        let removed = self.local.remove(&(doc_path.to_path_buf(), register));
        tracing::debug!(
            path = %doc_path.display(),
            register = %register,
            removed = removed.is_some(),
            "removed local bookmark"
        );
        removed
    }

    pub fn remove_global(&mut self, register: char) -> Option<BookmarkEntry> {
        let removed = self.global.remove(&register);
        tracing::debug!(
            register = %register,
            removed = removed.is_some(),
            "removed global bookmark"
        );
        removed
    }

    /// Picker order: active document's local marks (`a..z`), then global marks (`0..9`, `A..Z`).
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

#[cfg(test)]
mod tests {
    use super::*;

    fn local_entry(doc: &str, register: char, page: u32) -> BookmarkEntry {
        BookmarkEntry {
            scope_path: Some(PathBuf::from(doc)),
            register,
            target_path: PathBuf::from(doc),
            title: format!("local-{register}"),
            label: format!("p{page}"),
            page,
            norm_y: 0.25,
            norm_x: 0.0,
            updated_at: 100 + page as i64,
        }
    }

    fn global_entry(doc: &str, register: char, page: u32) -> BookmarkEntry {
        BookmarkEntry {
            scope_path: None,
            register,
            target_path: PathBuf::from(doc),
            title: format!("global-{register}"),
            label: format!("p{page}"),
            page,
            norm_y: 0.5,
            norm_x: 0.1,
            updated_at: 200 + page as i64,
        }
    }

    #[test]
    fn register_classification_helpers() {
        assert!(is_valid_mark_register('a'));
        assert!(is_valid_mark_register('z'));
        assert!(is_valid_mark_register('A'));
        assert!(is_valid_mark_register('Z'));
        assert!(is_valid_mark_register('0'));
        assert!(is_valid_mark_register('9'));
        assert!(!is_valid_mark_register('-'));
        assert!(!is_valid_mark_register(' '));

        assert!(is_local_register('a'));
        assert!(is_local_register('z'));
        assert!(!is_local_register('A'));
        assert!(!is_local_register('0'));
    }

    #[test]
    fn insert_local_and_global_and_overwrite() {
        let mut store = BookmarkStore::default();
        let doc1 = Path::new("/books/a.pdf");
        let doc2 = Path::new("/books/b.pdf");

        store.insert(local_entry("/books/a.pdf", 'a', 1));
        store.insert(local_entry("/books/b.pdf", 'a', 9));
        store.insert(global_entry("/books/a.pdf", 'A', 5));

        assert_eq!(store.get_for_doc(Some(doc1), 'a').map(|e| e.page), Some(1));
        assert!(store.get_for_doc(Some(doc1), 'a').unwrap().is_local());
        assert_eq!(store.get_for_doc(Some(doc2), 'a').map(|e| e.page), Some(9));
        assert_eq!(store.get_for_doc(None, 'a'), None);
        assert_eq!(store.get_for_doc(None, 'A').map(|e| e.page), Some(5));
        assert!(!store.get_for_doc(Some(doc2), 'A').unwrap().is_local());

        // Overwrite existing local and global registers.
        store.insert(local_entry("/books/a.pdf", 'a', 42));
        store.insert(global_entry("/books/b.pdf", 'A', 77));
        assert_eq!(store.get_for_doc(Some(doc1), 'a').map(|e| e.page), Some(42));
        assert_eq!(store.get_for_doc(Some(doc1), 'A').map(|e| e.page), Some(77));
        // Other document's local mark stays untouched.
        assert_eq!(store.get_for_doc(Some(doc2), 'a').map(|e| e.page), Some(9));
    }

    #[test]
    fn remove_local_and_remove_global() {
        let mut store = BookmarkStore::default();
        let doc1 = Path::new("/books/a.pdf");
        let doc2 = Path::new("/books/b.pdf");

        store.insert(local_entry("/books/a.pdf", 'a', 1));
        store.insert(local_entry("/books/b.pdf", 'a', 2));
        store.insert(global_entry("/books/a.pdf", 'G', 3));

        let removed_local = store.remove_local(doc1, 'a');
        assert_eq!(removed_local.map(|e| e.page), Some(1));
        assert_eq!(store.remove_local(doc1, 'a'), None);
        assert_eq!(store.get_for_doc(Some(doc2), 'a').map(|e| e.page), Some(2));

        let removed_global = store.remove_global('G');
        assert_eq!(removed_global.map(|e| e.page), Some(3));
        assert_eq!(store.remove_global('G'), None);
    }

    #[test]
    fn purge_path_removes_matching_local_and_global_entries() {
        let mut store = BookmarkStore::default();
        let doc1 = Path::new("/books/a.pdf");
        let doc2 = Path::new("/books/b.pdf");

        store.insert(local_entry("/books/a.pdf", 'a', 1));
        store.insert(local_entry("/books/a.pdf", 'b', 2));
        store.insert(global_entry("/books/a.pdf", 'A', 3));
        store.insert(local_entry("/books/b.pdf", 'a', 10));
        store.insert(global_entry("/books/b.pdf", 'B', 20));

        store.purge_path(doc1);

        assert_eq!(store.get_for_doc(Some(doc1), 'a'), None);
        assert_eq!(store.get_for_doc(Some(doc1), 'b'), None);
        assert_eq!(store.get_for_doc(None, 'A'), None);
        assert_eq!(store.get_for_doc(Some(doc2), 'a').map(|e| e.page), Some(10));
        assert_eq!(store.get_for_doc(None, 'B').map(|e| e.page), Some(20));
    }

    #[test]
    fn load_all_replaces_existing_entries() {
        let mut store = BookmarkStore::default();
        store.insert(local_entry("/books/old.pdf", 'a', 1));
        store.insert(global_entry("/books/old.pdf", 'Z', 9));

        store.load_all(vec![
            local_entry("/books/new.pdf", 'c', 4),
            global_entry("/books/new.pdf", '1', 7),
        ]);

        assert_eq!(
            store.get_for_doc(Some(Path::new("/books/old.pdf")), 'a'),
            None
        );
        assert_eq!(store.get_for_doc(None, 'Z'), None);
        assert_eq!(
            store
                .get_for_doc(Some(Path::new("/books/new.pdf")), 'c')
                .map(|e| e.page),
            Some(4)
        );
        assert_eq!(store.get_for_doc(None, '1').map(|e| e.page), Some(7));
    }

    #[test]
    fn list_for_picker_orders_active_local_then_global() {
        let mut store = BookmarkStore::default();
        let active = Path::new("/books/active.pdf");

        store.insert(local_entry("/books/active.pdf", 'z', 3));
        store.insert(local_entry("/books/active.pdf", 'a', 1));
        store.insert(local_entry("/books/active.pdf", 'm', 2));
        store.insert(local_entry("/books/other.pdf", 'b', 99));
        store.insert(global_entry("/books/other.pdf", 'Z', 40));
        store.insert(global_entry("/books/active.pdf", '0', 10));
        store.insert(global_entry("/books/other.pdf", 'A', 30));
        store.insert(global_entry("/books/active.pdf", '9', 20));

        let regs: Vec<char> = store
            .list_for_picker(Some(active))
            .into_iter()
            .map(|e| e.register)
            .collect();
        assert_eq!(regs, vec!['a', 'm', 'z', '0', '9', 'A', 'Z']);

        let global_only: Vec<char> = store
            .list_for_picker(None)
            .into_iter()
            .map(|e| e.register)
            .collect();
        assert_eq!(global_only, vec!['0', '9', 'A', 'Z']);
    }
}
