use super::*;

impl AppState {
    /// Run `f` against the active pane's library, then refresh visible covers:
    /// the shared tail of every `library.*` movement arm.
    pub(super) fn with_active_library(&mut self, f: impl FnOnce(&mut LibraryState, f32, f32)) {
        let _ = self.with_active_library_bool(|lib, w, h| {
            f(lib, w, h);
            false
        });
    }

    /// Bool variant for `library.right`: `true` means open the selected item,
    /// so covers refresh is skipped.
    pub(super) fn with_active_library_bool(
        &mut self,
        f: impl FnOnce(&mut LibraryState, f32, f32) -> bool,
    ) -> bool {
        let (pid, viewport_w, viewport_h) = {
            let p = self.active_pane();
            (p.id, p.last_viewport.0, p.last_viewport.1)
        };
        let opened = self
            .active_pane_mut()
            .library_mut()
            .is_some_and(|lib| f(lib, viewport_w, viewport_h));
        if !opened {
            self.request_visible_covers_for_pane_id(pid);
        }
        opened
    }

    pub fn open_library_in_active_pane(&mut self) {
        self.open_library_in_slot(self.active_slot);
    }

    pub fn open_library_in_slot(&mut self, slot: SplitSlot) {
        let pane_id = self.layout.active_pane(slot).id;
        // Already in the library: keep live state (scroll/filter/cursor) and just
        // refresh below.
        if matches!(
            self.layout.active_pane(slot).content,
            PaneContent::Library(_)
        ) {
            if slot == self.active_slot {
                self.after_pane_switch();
            }
            self.reload_library_in_pane(pane_id);
            return;
        }
        // Restore parked state when this pane had a library before (scroll/filter/
        // cursor preserved; the reload below refreshes data). Fresh panes build fresh.
        let mut state = if let Some(mut parked) = self.library.parked_libraries.remove(&pane_id) {
            parked.card_width = self.config.raw.calibre.card_width;
            parked
        } else {
            let mut state = LibraryState::from_config(&self.config.raw.calibre);
            let calibre_configured = !self.config.raw.calibre.library_path.trim().is_empty();
            if !calibre_configured || !self.library.last_calibre_books.is_empty() {
                let (items, sections) = build_library_items_and_sections(
                    self.library.last_calibre_books.clone(),
                    &self.user.saved_docs,
                    &self.analytics,
                );
                state.set_data(items, sections);
            }
            state.loading = calibre_configured;
            state
        };
        let (viewport_w, viewport_h) = self.layout.active_pane(slot).last_viewport;
        if viewport_w > 0.0 && viewport_h > 0.0 {
            state.clamp_scroll(viewport_w, viewport_h);
        }

        let pane_id = {
            let pane = self.layout.active_pane_mut(slot);
            pane.set_library(state);
            pane.id
        };
        self.pending_open.clear_pane(pane_id);
        self.clear_pane_render_state(pane_id);
        if slot == self.active_slot {
            self.after_pane_switch();
        }
        self.request_visible_covers_for_pane_id(pane_id);
        self.reload_library_in_pane(pane_id);
    }

    pub fn reload_library_in_pane(&mut self, pane_id: PaneId) {
        let lib_path = PathBuf::from(self.config.raw.calibre.library_path.trim());
        if lib_path.as_os_str().is_empty() {
            // Invalidate in-flight Calibre queries (sequence bump + applied mark)
            // so a late completion can't resurrect books after the path was cleared.
            self.library.reload_seq += 1;
            self.library.applied_seq = self.library.reload_seq;
            self.library.last_calibre_books = Vec::new();
            self.invalidate_covers();
            let (items, sections) = build_library_items_and_sections(
                Vec::new(),
                &self.user.saved_docs,
                &self.analytics,
            );
            for pane in self.layout.iter_mut() {
                if let Some(lib) = pane.library_mut() {
                    lib.set_data(items.clone(), sections.clone());
                }
            }
            for state in self.library.parked_libraries.values_mut() {
                state.set_data(items.clone(), sections.clone());
            }
            self.request_visible_covers_for_pane_id(pane_id);
            return;
        }

        self.library.reload_seq += 1;
        let seq = self.library.reload_seq;
        tracing::info!(?pane_id, seq, path = %lib_path.display(), "spawning calibre library reload");
        let tx = self.worker_events_tx.clone();
        crate::render::pool::spawn_named("leaf-library-reload", move || {
            let (calibre_books, error) = match query_calibre_library(&lib_path) {
                Ok(books) => (books, None),
                Err(err) => (Vec::new(), Some(err)),
            };
            crate::render::pool::send_event(
                &tx,
                WorkerEvent::LibraryLoaded {
                    pane_id,
                    seq,
                    calibre_books,
                    error,
                },
            );
        });
    }

    pub fn request_visible_covers_for_pane_id(&mut self, pane_id: PaneId) {
        let mut keep_keys: HashSet<String> = HashSet::new();
        for p in self.layout.iter() {
            if let Some(lib) = p.library() {
                let (viewport_w, viewport_h) = p.last_viewport;
                keep_keys.extend(lib.visible_item_keys_with_prefetch(viewport_w, viewport_h));
            }
        }

        let Some(pane) = self.layout.pane_by_id(pane_id) else {
            return;
        };
        let Some(lib) = pane.library() else {
            return;
        };
        let (viewport_w, viewport_h) = pane.last_viewport;
        let visible_keys = lib.visible_item_keys_with_prefetch(viewport_w, viewport_h);
        let covers_dir = self.xdg.covers_cache_dir();
        let priority = &self.config.raw.calibre.format_priority;

        let mut jobs = Vec::new();
        for key in visible_keys {
            // get() (not contains()) so requested covers bump LRU recency.
            if self.library.cover_cache.get(&key).is_some()
                || self.library.cover_cache.is_in_flight_or_failed(&key)
            {
                continue;
            }
            let Some(item) = lib.item_by_key(&key) else {
                continue;
            };
            let calibre_cover = item.cover_path().map(Path::to_path_buf);
            let doc_fallback = item.open_target(priority);
            if calibre_cover.is_none() && doc_fallback.is_none() {
                continue;
            }
            self.library.cover_cache.mark_in_flight(key.clone());
            let generation = self.library.cover_gen;
            jobs.push(RenderCoverJob {
                generation,
                item_key: key,
                calibre_cover,
                doc_fallback,
                covers_dir: covers_dir.clone(),
            });
        }
        let dropped = self.worker_mailbox().map_or_else(Vec::new, |mailbox| {
            mailbox.replace_cover_jobs(&keep_keys, jobs)
        });
        for key in dropped {
            self.library.cover_cache.unmark_in_flight(&key);
        }
    }

    fn resolve_library_open_slot(&mut self, in_split: bool) -> SplitSlot {
        if in_split {
            if !self.layout.is_dual() {
                self.split_active();
                SplitSlot::Secondary
            } else {
                match self.active_slot {
                    SplitSlot::Primary => SplitSlot::Secondary,
                    SplitSlot::Secondary => SplitSlot::Primary,
                }
            }
        } else {
            self.active_slot
        }
    }

    fn open_library_target(
        &mut self,
        path: &Path,
        jump_origin: Option<JumpTarget>,
        in_split: bool,
    ) {
        let target_slot = self.resolve_library_open_slot(in_split);
        let is_epub = DocFormat::detect(path).ok() == Some(DocFormat::Epub);
        let open_res = if is_epub {
            self.open_path_on_worker_in_slot_with_jump(path, target_slot, jump_origin)
                .map(|_| ())
        } else {
            self.open_path_in_slot_with_prompt(path, target_slot, jump_origin)
                .map(|_| ())
        };
        match open_res {
            Ok(()) if in_split => {
                self.active_slot = target_slot;
                self.after_pane_switch();
            }
            Ok(()) => {}
            Err(err) => {
                tracing::error!(path = %path.display(), ?target_slot, in_split, %err, "failed to open library item");
                self.toast_error("Open failed", err.to_string());
            }
        }
    }

    pub fn open_library_item_by_key(&mut self, key: &str, in_split: bool) {
        if let Some(lib) = self.active_pane_mut().library_mut() {
            lib.selected_key = Some(key.to_owned());
            self.open_selected_library_item(in_split);
            return;
        }
        let pid = self.active_pane().id;
        let target_opt = self
            .library
            .parked_libraries
            .get(&pid)
            .or_else(|| self.layout.iter().iter().find_map(|p| p.library()))
            .and_then(|lib| lib.all_items.iter().find(|it| it.key == key))
            .and_then(|it| {
                it.open_target(&self.config.raw.calibre.format_priority)
                    .map(|(_, path)| path)
            });
        let Some(path) = target_opt else {
            tracing::warn!(key, "cannot open library item: no readable format found");
            self.toast_warn(
                "Cannot open item",
                "No readable PDF/EPUB/CBZ format found for this book",
            );
            return;
        };
        self.open_library_target(&path, None, in_split);
    }

    pub fn open_selected_library_item(&mut self, in_split: bool) {
        let (target_opt, origin_opt, is_missing) = {
            let pane = self.active_pane();
            let Some(lib) = pane.library() else {
                return;
            };
            let Some(item) = lib.selected_item() else {
                return;
            };
            let target = item
                .open_target(&self.config.raw.calibre.format_priority)
                .map(|(_, path)| path);
            let origin = JumpTarget::library(item.key.clone(), lib.scroll_y);
            (target, Some(origin), item.is_missing())
        };
        let Some(path) = target_opt else {
            let msg = if is_missing {
                "File missing on disk (press dd to remove from Leaf Library)"
            } else {
                "No readable PDF/EPUB/CBZ format found for this book"
            };
            self.toast_warn("Cannot open item", msg);
            return;
        };
        self.open_library_target(&path, origin_opt, in_split);
    }

    pub fn delete_selected_local_item(&mut self) {
        let local_target = {
            let Some(lib) = self.active_pane().library() else {
                return;
            };
            let Some(item) = lib.selected_item() else {
                return;
            };
            item.local_path()
                .map(|p| (p.to_path_buf(), item.title().to_owned()))
        };

        let Some((path, title)) = local_target else {
            self.toast_warn(
                "Calibre item protected",
                "dd only removes non-Calibre entries from Leaf Library",
            );
            return;
        };

        self.user.saved_docs.remove(&path);
        tracing::info!(path = %path.display(), title = %title, "removed local item from library");
        self.library
            .cover_cache
            .remove(&crate::library::local_book_key(&path));
        self.user.recent_files.retain(|r| r.path != path);
        self.analytics.remove_doc(&path);
        self.user.bookmarks.purge_path(&path);
        self.user.highlights.purge_path(&path);
        self.caches.epub_layout_cache.remove(&path);
        if let Some(store) = &self.store {
            store.delete_doc_state(path.clone());
        }
        let mut panes_to_refresh = Vec::new();
        for pane in self.layout.iter_mut() {
            if let Some(lib) = pane.library_mut() {
                lib.remove_local_item(&path);
                panes_to_refresh.push(pane.id);
            }
        }
        // Parked libraries must not resurrect the deleted item.
        for state in self.library.parked_libraries.values_mut() {
            state.remove_local_item(&path);
        }
        for pid in panes_to_refresh {
            self.request_visible_covers_for_pane_id(pid);
        }
        self.refresh_selection_or_search_flag();
        self.toast_ok("Removed from Leaf Library", title);
    }

    /// Select a library item by key; a second click within 380ms opens it (timed
    /// via the injected `Clock`).
    pub fn on_library_item_click(&mut self, pane_id: PaneId, key: &str) {
        let now = self.clock.now();
        let is_double = self
            .pointer
            .last_library_click
            .as_ref()
            .is_some_and(|(t, p, k)| {
                *p == pane_id && k == key && now.duration_since(*t) <= Duration::from_millis(380)
            });
        self.pointer.last_library_click = Some((now, pane_id, key.to_owned()));

        if let Some(slot) = self.slot_for_pane_id(pane_id) {
            let (viewport_width, viewport_height) = self.layout.active_pane(slot).last_viewport;
            if let Some(library) = self.layout.active_pane_mut(slot).library_mut() {
                let _ = library.select_by_key(key, viewport_width, viewport_height);
            }
            if is_double {
                self.focus_pane(pane_id);
                self.open_selected_library_item(false);
                self.stage_visible_gpu_tiles(false);
            } else {
                self.request_visible_covers_for_pane_id(pane_id);
            }
        }
    }
}
