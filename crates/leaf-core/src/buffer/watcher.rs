use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use futures::channel::mpsc::Sender as EventSender;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::render::WorkerEvent;

enum WatcherMsg {
    Watch(PathBuf),
    Unwatch(PathBuf),
    FsEvent(Vec<PathBuf>),
    /// Paths removed from disk (a watched dir being deleted kills its
    /// inotify watch; a recreated dir needs a fresh watch() call).
    FsRemove(Vec<PathBuf>),
    Shutdown,
}

/// Watches parent directories of open buffers via `notify` (catching atomic
/// save-and-rename writes) and emits debounced `WorkerEvent::FileChangedOnDisk` events.
pub struct DocumentWatcher {
    tx: Sender<WatcherMsg>,
    handle: Option<JoinHandle<()>>,
}

impl DocumentWatcher {
    pub fn spawn(debounce_ms: u64, events_tx: EventSender<WorkerEvent>) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<WatcherMsg>();
        let fs_tx = tx.clone();

        let mut watcher: RecommendedWatcher =
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                if let Ok(ev) = res
                    && !ev.paths.is_empty()
                {
                    match &ev.kind {
                        // Metadata-only changes (touch/chmod) must not cycle
                        // the whole reload pipeline.
                        EventKind::Modify(notify::event::ModifyKind::Metadata(_)) => {}
                        EventKind::Remove(_) => {
                            let _ = fs_tx.send(WatcherMsg::FsRemove(ev.paths));
                        }
                        EventKind::Modify(_) | EventKind::Create(_) | EventKind::Any => {
                            let _ = fs_tx.send(WatcherMsg::FsEvent(ev.paths));
                        }
                        _ => {}
                    }
                }
            })
            .ok()?;

        let debounce = Duration::from_millis(debounce_ms);
        let handle = thread::Builder::new()
            .name("leaf-doc-watcher".to_owned())
            .spawn(move || {
                let mut watched_files: HashSet<PathBuf> = HashSet::new();
                let mut dir_counts: HashMap<PathBuf, usize> = HashMap::new();
                let mut pending_deadlines: HashMap<PathBuf, Instant> = HashMap::new();
                // Dirs whose rewatch failed because the directory was
                // not yet recreated when FsRemove was processed.
                // dir -> (next retry instant, failed attempts)
                let mut pending_rewatch: HashMap<PathBuf, (Instant, u32)> = HashMap::new();

                loop {
                    let mut next_timeout = pending_deadlines
                        .values()
                        .copied()
                        .min()
                        .map(|dl| dl.saturating_duration_since(Instant::now()));
                    if let Some(&(when, _)) = pending_rewatch.values().min_by_key(|(w, _)| *w) {
                        let retry = when.saturating_duration_since(Instant::now());
                        next_timeout = Some(match next_timeout {
                            Some(w) => w.min(retry),
                            None => retry,
                        });
                    }

                    let msg = match next_timeout {
                        Some(wait) => rx.recv_timeout(wait),
                        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                    };

                    match msg {
                        Ok(WatcherMsg::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                        Ok(WatcherMsg::Watch(path)) => {
                            if watched_files.insert(path.clone())
                                && let Some(parent) = path.parent()
                            {
                                let count = dir_counts.entry(parent.to_path_buf()).or_insert(0);
                                if *count == 0
                                    && watcher.watch(parent, RecursiveMode::NonRecursive).is_err()
                                {
                                    // Parent momentarily missing: retry
                                    // via the pending path instead of
                                    // silently never watching.
                                    pending_rewatch.entry(parent.to_path_buf()).or_insert_with(
                                        || (Instant::now() + Duration::from_millis(500), 0),
                                    );
                                }
                                *count += 1;
                            }
                        }
                        Ok(WatcherMsg::Unwatch(path)) => {
                            pending_deadlines.remove(&path);
                            if watched_files.remove(&path)
                                && let Some(parent) = path.parent()
                                && let Some(count) = dir_counts.get_mut(parent)
                            {
                                *count = count.saturating_sub(1);
                                if *count == 0 {
                                    dir_counts.remove(parent);
                                    let _ = watcher.unwatch(parent);
                                }
                            }
                        }
                        Ok(WatcherMsg::FsRemove(paths)) => {
                            for p in paths {
                                // The inotify watch died with the old
                                // directory inode. Re-watch: if the dir
                                // was recreated this installs a fresh
                                // watch; refcount recomputed from the
                                // surviving watched files.
                                let n = watched_files
                                    .iter()
                                    .filter(|f| f.parent() == Some(p.as_path()))
                                    .count();
                                use std::collections::hash_map::Entry;
                                let mut rewatch_failed = false;
                                match dir_counts.entry(p.clone()) {
                                    Entry::Occupied(mut e) => {
                                        let _ = watcher.unwatch(e.key());
                                        if n == 0 {
                                            e.remove();
                                        } else {
                                            if watcher
                                                .watch(e.key(), RecursiveMode::NonRecursive)
                                                .is_err()
                                            {
                                                rewatch_failed = true;
                                            }
                                            *e.get_mut() = n;
                                        }
                                    }
                                    Entry::Vacant(_) => {}
                                }
                                if rewatch_failed {
                                    pending_rewatch.entry(p.clone()).or_insert_with(|| {
                                        (Instant::now() + Duration::from_millis(500), 0)
                                    });
                                }
                            }
                        }
                        Ok(WatcherMsg::FsEvent(paths)) => {
                            let dl = Instant::now() + debounce;
                            for p in paths {
                                if watched_files.contains(&p) {
                                    pending_deadlines.insert(p, dl);
                                }
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                    }

                    // Retry pending rewatches (dir may have been recreated
                    // since FsRemove was processed), with exponential
                    // backoff capped at 30s and a hard attempt cap so a
                    // permanently deleted directory can't spin this
                    // thread forever.
                    {
                        let now = Instant::now();
                        let due: Vec<PathBuf> = pending_rewatch
                            .iter()
                            .filter(|(_, v)| v.0 <= now)
                            .map(|(d, _)| d.clone())
                            .collect();
                        for dir in due {
                            let n = watched_files
                                .iter()
                                .filter(|f| f.parent() == Some(dir.as_path()))
                                .count();
                            if n == 0 {
                                dir_counts.remove(&dir);
                                pending_rewatch.remove(&dir);
                                continue;
                            }
                            if dir.is_dir()
                                && watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok()
                            {
                                dir_counts.insert(dir.clone(), n);
                                pending_rewatch.remove(&dir);
                                continue;
                            }
                            let mut exhausted = false;
                            if let Some((when, attempts)) = pending_rewatch.get_mut(&dir) {
                                *attempts += 1;
                                if *attempts > 20 {
                                    exhausted = true;
                                } else {
                                    let shift = (*attempts).min(6);
                                    let delay = Duration::from_millis(500u64 << shift)
                                        .min(Duration::from_secs(30));
                                    *when = now + delay;
                                }
                            }
                            if exhausted {
                                pending_rewatch.remove(&dir);
                                // Let a future Watch re-attempt the watch
                                // instead of counting a phantom watch.
                                dir_counts.remove(&dir);
                            }
                        }
                    }

                    let now = Instant::now();
                    let ready: Vec<PathBuf> = pending_deadlines
                        .iter()
                        .filter(|&(_, &dl)| now >= dl)
                        .map(|(p, _)| p.clone())
                        .collect();
                    for p in ready {
                        pending_deadlines.remove(&p);
                        if watched_files.contains(&p) {
                            crate::render::pool::send_event(
                                &events_tx,
                                WorkerEvent::FileChangedOnDisk(p),
                            );
                        }
                    }
                }
            })
            .ok()?;

        Some(Self {
            tx,
            handle: Some(handle),
        })
    }

    pub fn watch(&self, canonical_path: &Path) {
        let _ = self
            .tx
            .send(WatcherMsg::Watch(canonical_path.to_path_buf()));
    }

    pub fn unwatch(&self, canonical_path: &Path) {
        let _ = self
            .tx
            .send(WatcherMsg::Unwatch(canonical_path.to_path_buf()));
    }
}

impl Drop for DocumentWatcher {
    fn drop(&mut self) {
        let _ = self.tx.send(WatcherMsg::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
