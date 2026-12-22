use super::*;

impl AppState {
    /// Run `f` against the active pane's library (if any), then
    /// refresh visible covers — the shared tail of every `library.*`
    /// movement command arm.
    pub(super) fn with_active_library(&mut self, f: impl FnOnce(&mut LibraryState, f32, f32)) {
        let _ = self.with_active_library_bool(|lib, w, h| {
            f(lib, w, h);
            false
        });
    }

    /// Bool variant for `library.right`: `true` means "open the
    /// selected item" (covers refresh skipped, caller opens).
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
        let (viewport_w, viewport_h) = self.layout.active_pane(slot).last_viewport;
        if viewport_w > 0.0 && viewport_h > 0.0 {
            state.clamp_scroll(viewport_w, viewport_h);
        }

        let pane_id = {
            let pane = self.layout.active_pane_mut(slot);
            pane.set_library(state);
            pane.id
        };
        self.pending_open_by_pane.remove(&pane_id);
        self.pending_page_spec_by_pane.remove(&pane_id);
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
        let dropped = self.worker_mailbox().map_or_else(Vec::new, |mailbox| {
            mailbox.replace_cover_jobs(&keep_keys, jobs)
        });
        for key in dropped {
            self.cover_cache.unmark_in_flight(&key);
        }
    }

    pub fn is_library_filter_editing(&self) -> bool {
        self.active_pane()
            .library()
            .is_some_and(|l| l.filter_editing)
    }

    /// Run `edit` against the active library's filter query while
    /// filter editing is active. `edit` returns whether the query
    /// changed; only then is the filter re-applied and the cursor
    /// kept visible. Covers refresh either way.
    fn edit_active_library_filter(&mut self, edit: impl FnOnce(&mut LibraryState) -> bool) {
        let (pane_id, viewport_w, viewport_h) = {
            let pane = self.active_pane();
            (pane.id, pane.last_viewport.0, pane.last_viewport.1)
        };
        if let Some(lib) = self.active_pane_mut().library_mut()
            && lib.filter_editing
            && edit(lib)
        {
            lib.apply_filter();
            lib.ensure_cursor_visible(viewport_w, viewport_h);
        }
        self.refresh_selection_or_search_flag();
        self.request_visible_covers_for_pane_id(pane_id);
    }

    pub fn handle_library_filter_char(&mut self, ch: char) {
        self.edit_active_library_filter(|lib| {
            lib.filter_query.push(ch);
            true
        });
    }

    pub(super) fn handle_library_filter_backspace(&mut self) {
        self.edit_active_library_filter(|lib| {
            lib.filter_query.pop();
            true
        });
    }

    pub(super) fn handle_library_filter_clear(&mut self) {
        self.edit_active_library_filter(|lib| {
            if lib.filter_query.is_empty() {
                false
            } else {
                lib.filter_query.clear();
                true
            }
        });
    }

    pub(super) fn handle_library_filter_delete_word(&mut self) {
        self.edit_active_library_filter(|lib| {
            if lib.filter_query.is_empty() {
                false
            } else {
                lib.filter_query = crate::picker::delete_last_word(&lib.filter_query);
                true
            }
        });
    }

    pub(super) fn handle_library_filter_submit(&mut self) {
        if let Some(lib) = self.active_pane_mut().library_mut()
            && lib.filter_editing
        {
            lib.filter_editing = false;
            lib.filter_saved = None;
            lib.filter_locked = !lib.filter_query.trim().is_empty();
        }
        self.refresh_selection_or_search_flag();
    }

    pub(super) fn handle_library_filter_cancel(&mut self) {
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
                SplitSlot::Secondary
            } else {
                match self.active_slot {
                    SplitSlot::Primary => SplitSlot::Secondary,
                    SplitSlot::Secondary => SplitSlot::Primary,
                }
            }
        } else {
            self.active_slot
        };

        let is_epub = DocFormat::detect(&path).ok() == Some(DocFormat::Epub);
        let jump_origin = jump_origin_opt.map(|(origin, _, _)| origin);
        let open_res = if is_epub {
            self.open_path_on_worker_in_slot_with_jump(&path, target_slot, jump_origin)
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

    /// Select a library item by key, opening it on a double-click within 380ms
    /// measured via the injected `Clock`.
    pub fn on_library_item_click(&mut self, pane_id: PaneId, key: &str) {
        let now = self.clock.now();
        let is_double = self.last_library_click.as_ref().is_some_and(|(t, p, k)| {
            *p == pane_id && k == key && now.duration_since(*t) <= Duration::from_millis(380)
        });
        self.last_library_click = Some((now, pane_id, key.to_owned()));

        if let Some(slot) = self.slot_for_pane_id(pane_id) {
            let (viewport_width, viewport_height) = self.layout.active_pane(slot).last_viewport;
            if let Some(library) = self.layout.active_pane_mut(slot).library_mut() {
                let _ = library.select_by_key(key, viewport_width, viewport_height);
            }
            if is_double {
                self.open_selected_library_item(false);
                self.stage_visible_gpu_tiles(false);
            } else {
                self.request_visible_covers_for_pane_id(pane_id);
            }
        }
    }
}
