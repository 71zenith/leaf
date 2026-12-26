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

type PendingRewatch = HashMap<PathBuf, (Instant, u32)>;

fn schedule_rewatch(pending: &mut PendingRewatch, dir: &Path) {
    pending
        .entry(dir.to_path_buf())
        .or_insert_with(|| (Instant::now() + Duration::from_millis(500), 0));
}

fn watched_file_count(watched_files: &HashSet<PathBuf>, dir: &Path) -> usize {
    watched_files
        .iter()
        .filter(|file| file.parent() == Some(dir))
        .count()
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

        let send_fs = move |msg: WatcherMsg, label: &str| {
            if let Err(err) = fs_tx.send(msg) {
                tracing::debug!(%err, "{label}");
            }
        };
        let mut watcher: RecommendedWatcher =
            match notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
                Ok(event) if !event.paths.is_empty() => match &event.kind {
                    // Metadata-only changes (touch/chmod) must not cycle
                    // the whole reload pipeline.
                    EventKind::Modify(notify::event::ModifyKind::Metadata(_)) => {}
                    EventKind::Remove(_) => send_fs(
                        WatcherMsg::FsRemove(event.paths),
                        "watcher callback failed to send FsRemove",
                    ),
                    EventKind::Modify(_) | EventKind::Create(_) | EventKind::Any => send_fs(
                        WatcherMsg::FsEvent(event.paths),
                        "watcher callback failed to send FsEvent",
                    ),
                    _ => {}
                },
                Ok(_) => {}
                Err(err) => tracing::warn!(%err, "file watcher notify error"),
            }) {
                Ok(w) => w,
                Err(err) => {
                    tracing::error!(%err, "failed to create file watcher");
                    return None;
                }
            };

        let debounce = Duration::from_millis(debounce_ms);
        let handle = match thread::Builder::new()
            .name("leaf-doc-watcher".to_owned())
            .spawn(move || {
                tracing::debug!(debounce_ms, "document watcher thread started");
                let mut watched_files: HashSet<PathBuf> = HashSet::new();
                let mut dir_counts: HashMap<PathBuf, usize> = HashMap::new();
                let mut pending_deadlines: HashMap<PathBuf, Instant> = HashMap::new();
                // Dirs whose rewatch failed because the dir was not yet recreated
                // after FsRemove: dir -> (next retry instant, failed attempts).
                let mut pending_rewatch: PendingRewatch = HashMap::new();

                loop {
                    let mut next_timeout = pending_deadlines
                        .values()
                        .copied()
                        .min()
                        .map(|deadline| deadline.saturating_duration_since(Instant::now()));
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
                                    && let Err(err) =
                                        watcher.watch(parent, RecursiveMode::NonRecursive)
                                {
                                    // Parent missing: retry rather than never watching.
                                    tracing::warn!(dir = %parent.display(), %err, "failed to watch parent directory; scheduling rewatch");
                                    schedule_rewatch(&mut pending_rewatch, parent);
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
                                    if let Err(err) = watcher.unwatch(parent) { tracing::debug!(dir = %parent.display(), %err, "failed to unwatch parent directory"); }
                                }
                            }
                        }
                        Ok(WatcherMsg::FsRemove(paths)) => {
                            for path in paths {
                                // The inotify watch died with the old inode: re-watch (a recreated
                                // dir gets a fresh watch) and recompute the refcount from survivors.
                                let n = watched_file_count(&watched_files, &path);
                                use std::collections::hash_map::Entry;
                                let mut rewatch_failed = false;
                                match dir_counts.entry(path.clone()) {
                                    Entry::Occupied(mut e) => {
                                        if let Err(err) = watcher.unwatch(e.key()) { tracing::debug!(dir = %e.key().display(), %err, "failed to unwatch removed directory"); }
                                        if n == 0 {
                                            e.remove();
                                        } else {
                                            if let Err(err) = watcher.watch(e.key(), RecursiveMode::NonRecursive) {
                                                tracing::warn!(dir = %e.key().display(), %err, "rewatch after directory removal failed; scheduling backoff");
                                                rewatch_failed = true;
                                            }
                                            *e.get_mut() = n;
                                        }
                                    }
                                    Entry::Vacant(_) => {}
                                }
                                if rewatch_failed {
                                    schedule_rewatch(&mut pending_rewatch, &path);
                                }
                            }
                        }
                        Ok(WatcherMsg::FsEvent(paths)) => {
                            let deadline = Instant::now() + debounce;
                            for path in paths {
                                if watched_files.contains(&path) {
                                    pending_deadlines.insert(path, deadline);
                                }
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                    }

                    // Retry pending rewatches with exponential backoff capped at 30s and a
                    // hard attempt cap, so a permanently deleted dir cannot spin this thread.
                    {
                        let now = Instant::now();
                        let due: Vec<PathBuf> = pending_rewatch
                            .iter()
                            .filter(|(_, v)| v.0 <= now)
                            .map(|(d, _)| d.clone())
                            .collect();
                        for dir in due {
                            let n = watched_file_count(&watched_files, &dir);
                            if n == 0 {
                                dir_counts.remove(&dir);
                                pending_rewatch.remove(&dir);
                                continue;
                            }
                            if dir.is_dir() {
                                match watcher.watch(&dir, RecursiveMode::NonRecursive) {
                                    Ok(()) => {
                                        tracing::info!(dir = %dir.display(), files = n, "rewatch succeeded");
                                        dir_counts.insert(dir.clone(), n);
                                        pending_rewatch.remove(&dir);
                                        // Schedule reload for watched files recreated while the parent dir was unwatched.
                                        for path in &watched_files {
                                            if path.parent() == Some(dir.as_path())
                                                && path.is_file()
                                            {
                                                pending_deadlines.insert(path.clone(), now);
                                            }
                                        }
                                        continue;
                                    }
                                    Err(err) => {
                                        tracing::debug!(dir = %dir.display(), %err, "rewatch retry failed");
                                    }
                                }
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
                                    tracing::debug!(
                                        dir = %dir.display(),
                                        attempt = *attempts,
                                        delay_ms = delay.as_millis() as u64,
                                        "scheduled rewatch backoff retry"
                                    );
                                }
                            }
                            if exhausted {
                                tracing::warn!(dir = %dir.display(), "rewatch retries exhausted; dropping directory watch");
                                pending_rewatch.remove(&dir);
                                // Let a future Watch re-attempt instead of counting a phantom watch.
                                dir_counts.remove(&dir);
                            }
                        }
                    }

                    let now = Instant::now();
                    let ready: Vec<PathBuf> = pending_deadlines
                        .iter()
                        .filter(|&(_, &deadline)| now >= deadline)
                        .map(|(path, _)| path.clone())
                        .collect();
                    for path in ready {
                        pending_deadlines.remove(&path);
                        if watched_files.contains(&path) {
                            tracing::debug!(path = %path.display(), "emitting debounced FileChangedOnDisk");
                            crate::render::pool::send_event(
                                &events_tx,
                                WorkerEvent::FileChangedOnDisk(path),
                            );
                        }
                    }
                }
            }) {
            Ok(h) => h,
            Err(err) => {
                tracing::error!(%err, "failed to spawn document watcher thread");
                return None;
            }
        };

        Some(Self {
            tx,
            handle: Some(handle),
        })
    }

    pub fn watch(&self, canonical_path: &Path) {
        if let Err(err) = self
            .tx
            .send(WatcherMsg::Watch(canonical_path.to_path_buf()))
        {
            tracing::debug!(path = %canonical_path.display(), %err, "failed to enqueue watcher Watch message");
        }
    }

    pub fn unwatch(&self, canonical_path: &Path) {
        if let Err(err) = self
            .tx
            .send(WatcherMsg::Unwatch(canonical_path.to_path_buf()))
        {
            tracing::debug!(path = %canonical_path.display(), %err, "failed to enqueue watcher Unwatch message");
        }
    }
}

impl Drop for DocumentWatcher {
    fn drop(&mut self) {
        if let Err(err) = self.tx.send(WatcherMsg::Shutdown) {
            tracing::debug!(%err, "failed to send watcher Shutdown message");
        }
        if let Some(h) = self.handle.take()
            && h.join().is_err()
        {
            tracing::warn!("document watcher thread panicked on shutdown");
        }
    }
}
