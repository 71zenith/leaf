use super::*;

impl AppState {
    /// Run `f` against the active pane's library (if any), then
    /// refresh visible covers — the shared tail of every `library.*`
    /// movement command arm.
    pub(super) fn with_active_library(&mut self, f: impl FnOnce(&mut LibraryState, f32, f32)) {
        let (pid, vw, vh) = {
            let p = self.active_pane();
            (p.id, p.last_viewport.0, p.last_viewport.1)
        };
        if let Some(lib) = self.active_pane_mut().library_mut() {
            f(lib, vw, vh);
        }
        self.request_visible_covers_for_pane_id(pid);
    }

    /// Bool variant for `library.right`: `true` means "open the
    /// selected item" (covers refresh skipped, caller opens).
    pub(super) fn with_active_library_bool(
        &mut self,
        f: impl FnOnce(&mut LibraryState, f32, f32) -> bool,
    ) -> bool {
        let (pid, vw, vh) = {
            let p = self.active_pane();
            (p.id, p.last_viewport.0, p.last_viewport.1)
        };
        let opened = self
            .active_pane_mut()
            .library_mut()
            .is_some_and(|lib| f(lib, vw, vh));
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
        // Already in the library: keep the live state (scroll/filter/
        // cursor) and just refresh it below.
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
        // Restore the parked state when this pane had a library before
        // (scroll/filter/cursor preserved; the reload below refreshes
        // the data asynchronously). Fresh panes build from scratch.
        let mut state = if let Some(mut parked) = self.parked_libraries.remove(&pane_id) {
            parked.card_width = self.config.raw.calibre.card_width;
            parked
        } else {
            let mut state = LibraryState::from_config(&self.config.raw.calibre);
            let calibre_configured = !self.config.raw.calibre.library_path.trim().is_empty();
            if !calibre_configured || !self.last_calibre_books.is_empty() {
                let (items, sections) = build_library_items_and_sections(
                    self.last_calibre_books.clone(),
                    &self.saved_docs,
                    &self.analytics,
                );
                state.set_data(items, sections);
            }
            state.loading = calibre_configured;
            state
        };
        // Clamp restored scroll to the current pane size.
        let (vw, vh) = self.layout.active_pane(slot).last_viewport;
        if vw > 0.0 && vh > 0.0 {
            state.clamp_scroll(vw, vh);
        }

        let pane_id = {
            let pane = self.layout.active_pane_mut(slot);
            pane.set_library(state);
            pane.id
        };
        self.pending_open_by_pane.remove(&pane_id);
        self.tiles.clear_pane_protected(pane_id);
        if slot == self.active_slot {
            self.after_pane_switch();
        }
        self.request_visible_covers_for_pane_id(pane_id);
        self.reload_library_in_pane(pane_id);
    }

    pub fn reload_library_in_pane(&mut self, pane_id: PaneId) {
        let lib_path = PathBuf::from(self.config.raw.calibre.library_path.trim());
        if lib_path.as_os_str().is_empty() {
            // Invalidate any in-flight Calibre query (sequence bump +
            // applied mark) so its completion cannot resurrect books
            // after the path was cleared.
            self.library_reload_seq += 1;
            self.library_applied_seq = self.library_reload_seq;
            self.last_calibre_books = Vec::new();
            self.invalidate_covers();
            let (items, sections) =
                build_library_items_and_sections(Vec::new(), &self.saved_docs, &self.analytics);
            for pane in self.layout.iter_mut() {
                if let Some(lib) = pane.library_mut() {
                    lib.set_data(items.clone(), sections.clone());
                }
            }
            for state in self.parked_libraries.values_mut() {
                state.set_data(items.clone(), sections.clone());
            }
            self.request_visible_covers_for_pane_id(pane_id);
            return;
        }

        self.library_reload_seq += 1;
        let seq = self.library_reload_seq;
        let tx = self.worker_events_tx.clone();
        std::thread::spawn(move || {
            let res = query_calibre_library(&lib_path);
            match res {
                Ok(calibre_books) => {
                    crate::render::pool::send_event(
                        &tx,
                        WorkerEvent::LibraryLoaded {
                            pane_id,
                            seq,
                            calibre_books,
                            error: None,
                        },
                    );
                }
                Err(err) => {
                    crate::render::pool::send_event(
                        &tx,
                        WorkerEvent::LibraryLoaded {
                            pane_id,
                            seq,
                            calibre_books: Vec::new(),
                            error: Some(err),
                        },
                    );
                }
            }
        });
    }

    pub fn request_visible_covers_for_pane_id(&mut self, pane_id: PaneId) {
        let mut keep_keys: HashSet<String> = HashSet::new();
        for p in self.layout.iter() {
            if let Some(lib) = p.library() {
                let (vw, vh) = p.last_viewport;
                keep_keys.extend(lib.visible_item_keys_with_prefetch(vw, vh));
            }
        }

        let Some(pane) = self.layout.pane_by_id(pane_id) else {
            return;
        };
        let Some(lib) = pane.library() else {
            return;
        };
        let (vw, vh) = pane.last_viewport;
        let visible_keys = lib.visible_item_keys_with_prefetch(vw, vh);
        let covers_dir = self.xdg.covers_cache_dir();
        let priority = &self.config.raw.calibre.format_priority;

        let mut jobs = Vec::new();
        for key in visible_keys {
            // get() (not contains()) so requested covers bump LRU recency.
            if self.cover_cache.get(&key).is_some() || self.cover_cache.is_in_flight_or_failed(&key)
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
            self.cover_cache.mark_in_flight(key.clone());
            let generation = self.cover_gen;
            jobs.push(RenderCoverJob {
                generation,
                item_key: key,
                calibre_cover,
                doc_fallback,
                covers_dir: covers_dir.clone(),
            });
        }
        let dropped = self.pool.mailbox().replace_cover_jobs(&keep_keys, jobs);
        for key in dropped {
            self.cover_cache.unmark_in_flight(&key);
        }
    }

    pub fn is_library_filter_editing(&self) -> bool {
        self.active_pane()
            .library()
            .is_some_and(|l| l.filter_editing)
    }

    pub fn handle_library_filter_char(&mut self, ch: char) {
        let (pid, vw, vh) = {
            let p = self.active_pane();
            (p.id, p.last_viewport.0, p.last_viewport.1)
        };
        if let Some(lib) = self.active_pane_mut().library_mut()
            && lib.filter_editing
        {
            lib.filter_query.push(ch);
            lib.apply_filter();
            lib.ensure_cursor_visible(vw, vh);
        }
        self.refresh_selection_or_search_flag();
        self.request_visible_covers_for_pane_id(pid);
    }

    pub fn handle_library_filter_backspace(&mut self) {
        let (pid, vw, vh) = {
            let p = self.active_pane();
            (p.id, p.last_viewport.0, p.last_viewport.1)
        };
        if let Some(lib) = self.active_pane_mut().library_mut()
            && lib.filter_editing
        {
            lib.filter_query.pop();
            lib.apply_filter();
            lib.ensure_cursor_visible(vw, vh);
        }
        self.refresh_selection_or_search_flag();
        self.request_visible_covers_for_pane_id(pid);
    }

    pub fn handle_library_filter_clear(&mut self) {
        let (pid, vw, vh) = {
            let p = self.active_pane();
            (p.id, p.last_viewport.0, p.last_viewport.1)
        };
        if let Some(lib) = self.active_pane_mut().library_mut()
            && lib.filter_editing
            && !lib.filter_query.is_empty()
        {
            lib.filter_query.clear();
            lib.apply_filter();
            lib.ensure_cursor_visible(vw, vh);
        }
        self.refresh_selection_or_search_flag();
        self.request_visible_covers_for_pane_id(pid);
    }

    pub fn handle_library_filter_delete_word(&mut self) {
        let (pid, vw, vh) = {
            let p = self.active_pane();
            (p.id, p.last_viewport.0, p.last_viewport.1)
        };
        if let Some(lib) = self.active_pane_mut().library_mut()
            && lib.filter_editing
            && !lib.filter_query.is_empty()
        {
            lib.filter_query = crate::picker::delete_last_word(&lib.filter_query);
            lib.apply_filter();
            lib.ensure_cursor_visible(vw, vh);
        }
        self.refresh_selection_or_search_flag();
        self.request_visible_covers_for_pane_id(pid);
    }

    pub fn handle_library_filter_submit(&mut self) {
        if let Some(lib) = self.active_pane_mut().library_mut()
            && lib.filter_editing
        {
            lib.filter_editing = false;
            lib.filter_saved = None;
            lib.filter_locked = !lib.filter_query.trim().is_empty();
        }
        self.refresh_selection_or_search_flag();
    }

    pub fn handle_library_filter_cancel(&mut self) {
        let pid = self.active_pane().id;
        if let Some(lib) = self.active_pane_mut().library_mut() {
            // Esc reverts to the locked filter from before editing
            // started; only an unedited empty state clears outright.
            match lib.filter_saved.take() {
                Some((query, locked)) if locked || !query.is_empty() => {
                    lib.filter_query = query;
                    lib.filter_locked = locked;
                    lib.filter_editing = false;
                    lib.apply_filter();
                }
                _ => lib.clear_filter(),
            }
        }
        self.refresh_selection_or_search_flag();
        self.request_visible_covers_for_pane_id(pid);
    }

    pub fn open_selected_library_item(&mut self, in_split: bool) {
        let (target_opt, jump_origin_opt) = {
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
            (
                target,
                Some((origin, item.title().to_owned(), item.is_missing())),
            )
        };

        let Some(path) = target_opt else {
            let msg = if jump_origin_opt.as_ref().is_some_and(|(_, _, miss)| *miss) {
                "File missing on disk (press dd to remove from Leaf Library)"
            } else {
                "No readable PDF/EPUB/CBZ format found for this book"
            };
            self.push_toast(NotifySeverity::Warn, "Cannot open item", msg);
            return;
        };

        let target_slot = if in_split {
            if !self.layout.is_dual() {
                self.split_active();
            }
            match self.active_slot {
                SplitSlot::Primary => SplitSlot::Secondary,
                SplitSlot::Secondary => SplitSlot::Primary,
            }
        } else {
            self.active_slot
        };

        let is_epub = DocFormat::detect(&path).ok() == Some(DocFormat::Epub);
        let jump_origin = jump_origin_opt.map(|(origin, _, _)| origin);
        let open_res = if is_epub {
            self.open_path_async_in_slot_with_jump(&path, target_slot, jump_origin)
                .map(|_| ())
        } else {
            self.open_path_in_slot(&path, target_slot).map(|_| {
                if let Some(origin) = jump_origin {
                    self.layout
                        .active_pane_mut(target_slot)
                        .jumplist
                        .push(origin);
                }
            })
        };

        match open_res {
            Ok(()) => {
                if in_split {
                    self.active_slot = target_slot;
                    self.after_pane_switch();
                }
            }
            Err(err) => {
                self.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
            }
        }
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
            self.push_toast(
                NotifySeverity::Warn,
                "Calibre item protected",
                "dd only removes non-Calibre entries from Leaf Library",
            );
            return;
        };

        self.saved_docs.remove(&path);
        self.cover_cache
            .remove(&crate::library::local_book_key(&path));
        self.recent_files.retain(|r| r.path != path);
        self.analytics.remove_doc(&path);
        self.bookmarks.purge_path(&path);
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
        for state in self.parked_libraries.values_mut() {
            state.remove_local_item(&path);
        }
        for pid in panes_to_refresh {
            self.request_visible_covers_for_pane_id(pid);
        }
        self.refresh_selection_or_search_flag();
        self.push_toast(NotifySeverity::Ok, "Removed from Leaf Library", title);
    }
}
