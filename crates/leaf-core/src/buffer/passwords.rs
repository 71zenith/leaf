use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Session-only passwords keyed by canonical document path, shared with the
/// worker pool. Deliberately never serialized to SQLite or config.
#[derive(Clone, Default)]
pub struct PasswordStore {
    inner: Arc<Mutex<HashMap<PathBuf, String>>>,
}

impl fmt::Debug for PasswordStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordStore")
            .field("entries", &self.len())
            .finish()
    }
}

impl PasswordStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, path: PathBuf, password: String) {
        let count = {
            let mut guard = self.inner.lock().expect("password store lock poisoned");
            guard.insert(path.clone(), password);
            guard.len()
        };
        tracing::debug!(path = %path.display(), entries = count, "cached session password");
    }

    pub fn get(&self, path: &Path) -> Option<String> {
        self.inner
            .lock()
            .expect("password store lock poisoned")
            .get(path)
            .cloned()
    }

    pub fn remove(&self, path: &Path) {
        let removed = self
            .inner
            .lock()
            .expect("password store lock poisoned")
            .remove(path)
            .is_some();
        if removed {
            tracing::debug!(path = %path.display(), "removed cached session password");
        }
    }

    fn len(&self) -> usize {
        self.inner
            .lock()
            .expect("password store lock poisoned")
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_shares_entries_across_clones_without_leaking_in_debug() {
        let store = PasswordStore::new();
        let clone = store.clone();
        let path = PathBuf::from("/tmp/secret.pdf");
        store.set(path.clone(), "hunter2".to_owned());
        assert_eq!(clone.get(&path).as_deref(), Some("hunter2"));
        let debug = format!("{store:?}");
        assert!(!debug.contains("hunter2"));
        clone.remove(&path);
        assert_eq!(store.get(&path), None);
    }
}
