use super::*;

impl AppState {
    pub(super) fn build_picker_lists(&self) -> (Vec<&Buffer>, Vec<BookmarkEntry>) {
        let mru_buffers: Vec<&Buffer> = self
            .buffers
            .mru_ids()
            .iter()
            .filter_map(|&id| self.buffers.get(id))
            .collect();
        let active_path = self.active_buffer().map(|b| b.path.as_path());
        let bookmarks = self.user.bookmarks.list_for_picker(active_path);
        (mru_buffers, bookmarks)
    }

    fn picker_context<'a>(
        &'a self,
        mru_buffers: &'a [&'a Buffer],
        bookmarks: &'a [BookmarkEntry],
        dicts: &'a [crate::dict::DictMetadata],
    ) -> PickerContext<'a> {
        PickerContext {
            commands: &self.cmd.commands,
            config: &self.config,
            active_buffer: self.active_buffer(),
            mru_buffers,
            recent_files: &self.user.recent_files,
            bookmarks,
            mru_ex_commands: &self.user.mru_ex_commands,
            command_frecency: &self.user.command_frecency,
            now_unix_secs: self.clock.unix_secs(),
            search_hits: &self.search.state.hits,
            yank_ring: &self.sel_vis.yank_ring,
            highlights: self.user.highlights.all(),
            dicts,
            workspaces: &self.user.workspaces,
            library: self
                .active_pane()
                .library()
                .or_else(|| self.library.parked_libraries.get(&self.active_pane().id))
                .or_else(|| self.layout.iter().iter().find_map(|p| p.library())),
        }
    }

    pub fn open_library_search_picker(&mut self) {
        let pid = self.active_pane().id;
        let has_lib = self.active_pane().library().is_some()
            || self.library.parked_libraries.contains_key(&pid)
            || self.layout.iter().iter().any(|p| p.library().is_some());
        if !has_lib {
            // Lazily populate a parked LibraryState so searching works from any document.
            let mut state = LibraryState::from_config(&self.config.raw.calibre);
            let (items, sections) = build_library_items_and_sections(
                self.library.last_calibre_books.clone(),
                &self.user.saved_docs,
                &self.analytics,
            );
            state.set_data(items, sections);
            self.library.parked_libraries.insert(pid, state);
            if !self.config.raw.calibre.library_path.trim().is_empty()
                && self.library.last_calibre_books.is_empty()
            {
                self.reload_library_in_pane(pid);
            }
        }
        self.open_picker(PickerSource::Library);
    }

    pub fn open_picker(&mut self, source: PickerSource) {
        if source != PickerSource::Password {
            self.passwords.request = None;
        }
        // Mouse openers can arrive from Visual/LinkHints/etc, where the keyboard
        // router cannot open pickers: clear pendings, then unwind fully
        // (exit_submode_to_base alone leaves Visual alive with a stale cursor).
        self.clear_visual_pendings();
        self.cmd.input_router.resolver.clear();
        if self.surfaces().exclusive().is_submode() {
            self.exit_submode_to_base();
        }
        if source.is_search() {
            self.search.state.backward = source.is_search_backward();
        }
        let pane = self.active_pane();
        let origin = (pane.buffer_id, pane.anchor, pane.active_page);
        let (mru_buffers, bookmarks) = self.build_picker_lists();
        let dicts = if source == PickerSource::Dicts {
            match crate::dict::list_dictionaries(&self.xdg.dicts_db()) {
                Ok(list) => list,
                Err(err) => {
                    tracing::warn!(%err, "failed to list dictionaries for picker");
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        tracing::debug!(?source, "opening picker");
        let ctx = self.picker_context(&mru_buffers, &bookmarks, &dicts);
        let mut picker = PickerState::open(source, &ctx, origin);
        if source.is_search() && !self.search.state.query.is_empty() {
            picker.set_query(self.search.state.query.clone(), &ctx);
            picker
                .refresh_search_results(&self.search.state.hits, self.search_picker_header_note());
        }
        self.overlays.picker = Some(picker);
        // The exclusive picker supersedes the settings menu; Esc would otherwise
        // unwind the picker and strand the menu.
        if matches!(
            self.overlays.float.as_ref().map(|f| &f.payload),
            Some(crate::float::FloatPayload::SettingsMenu { .. })
        ) {
            self.overlays.float = None;
        }
    }

    pub(super) fn search_picker_header_note(&self) -> Option<String> {
        if self.search.state.query.trim().is_empty() {
            return None;
        }
        if !self.search.state.done {
            Some(format!(
                "indexing {}/{} · {} hits",
                self.search.state.scanned_pages,
                self.search.state.total_pages,
                self.search.state.hits.len()
            ))
        } else {
            Some(format!("{} hits", self.search.state.hits.len()))
        }
    }

    pub(super) fn with_active_picker(
        &mut self,
        f: impl FnOnce(&mut PickerState, &PickerContext<'_>),
    ) {
        let mut picker = self.overlays.picker.take();
        if let Some(picker_ref) = &mut picker {
            let (mru_buffers, bookmarks) = self.build_picker_lists();
            let dicts = if picker_ref.source == PickerSource::Dicts {
                match crate::dict::list_dictionaries(&self.xdg.dicts_db()) {
                    Ok(list) => list,
                    Err(err) => {
                        tracing::warn!(%err, "failed to list dictionaries while updating picker");
                        Vec::new()
                    }
                }
            } else {
                Vec::new()
            };
            let ctx = self.picker_context(&mru_buffers, &bookmarks, &dicts);
            f(picker_ref, &ctx);
        }
        self.overlays.picker = picker;
        self.apply_picker_live_preview();
    }

    pub fn update_picker_query(&mut self, query: String) {
        let search_info = self
            .overlays
            .picker
            .as_ref()
            .filter(|p| p.source.is_search())
            .map(|p| p.source.is_search_backward());
        if let Some(backward) = search_info {
            if let Some(picker) = &mut self.overlays.picker {
                picker.query = query.clone();
            }
            if query.trim().chars().count() < 2 {
                // Below the min-length gate: clear now (also cancels in-flight
                // scans via generation bump).
                self.start_search_with_options(String::new(), backward, false);
            } else {
                // Debounce so typing doesn't restart a whole-book scan (and flicker
                // results) each keystroke; the seq bump supersedes any armed timer.
                self.search.debounce_seq += 1;
                let seq = self.search.debounce_seq;
                let delay_ms = crate::config::constants::SEARCH_DEBOUNCE_MS;
                self.pending_effects
                    .push(EngineEffect::ScheduleSearchDebounce { seq, delay_ms });
            }
            return;
        }
        self.with_active_picker(|picker_ref, ctx| picker_ref.set_query(query, ctx));
    }

    pub fn picker_clear_query(&mut self) {
        if self
            .overlays
            .picker
            .as_ref()
            .is_some_and(|p| p.source.is_search())
        {
            self.update_picker_query(String::new());
        } else {
            self.with_active_picker(|picker_ref, ctx| picker_ref.clear_query(ctx));
        }
    }

    pub fn edit_picker_query(&mut self, edit: crate::picker::PickerEdit) {
        let is_search = self
            .overlays
            .picker
            .as_ref()
            .is_some_and(|p| p.source.is_search());
        let mut changed = false;
        let mut next_query = String::new();
        self.with_active_picker(|picker_ref, ctx| {
            changed = picker_ref.apply_edit(edit, !is_search, ctx);
            if is_search && changed {
                next_query = picker_ref.query.clone();
            }
        });
        if is_search && changed {
            let next_cursor = self.overlays.picker.as_ref().map_or(0, |p| p.query_cursor);
            self.update_picker_query(next_query);
            if let Some(picker) = &mut self.overlays.picker {
                picker.query_cursor = next_cursor;
            }
        }
    }

    pub fn picker_delete_word(&mut self) {
        if let Some(picker) = &self.overlays.picker
            && picker.source.is_search()
        {
            let (next, next_cursor) =
                crate::picker::delete_word_before_cursor(&picker.query, picker.query_cursor);
            self.update_picker_query(next);
            if let Some(picker) = &mut self.overlays.picker {
                picker.query_cursor = next_cursor;
            }
            return;
        }
        self.with_active_picker(|picker_ref, ctx| picker_ref.delete_word_backwards(ctx));
    }

    pub fn move_picker_selection(&mut self, delta: isize) {
        if let Some(picker) = &mut self.overlays.picker
            && picker.move_selection(delta)
        {
            self.apply_picker_live_preview();
        }
    }

    /// Transient live preview: move the viewport without Jump List, SQLite writes,
    /// or `AdjacentPrefetch`.
    pub(super) fn apply_picker_live_preview(&mut self) {
        if !self.config.raw.picker.live_preview {
            return;
        }
        let active_buffer_id = self.active_pane().buffer_id;
        let search_matches_active =
            active_buffer_id.is_some() && active_buffer_id == self.search.state.buffer_id;
        let active_path = self.active_buffer().map(|b| b.path.clone());
        let Some(picker) = &mut self.overlays.picker else {
            return;
        };
        if !picker.source.supports_live_preview() {
            return;
        }
        let Some(candidate) = picker.selected_candidate().cloned() else {
            return;
        };
        match candidate.payload {
            PickerPayload::Toc { page_idx, norm_y } => {
                picker.preview_moved = true;
                self.jump_to_page_transient(self.active_slot, page_idx, 0.0, norm_y);
            }
            PickerPayload::SearchHit {
                page_idx,
                norm_y,
                hit_idx,
            } if search_matches_active => {
                picker.preview_moved = true;
                let hit_x = self
                    .search
                    .state
                    .hits
                    .get(hit_idx)
                    .map(|h| h.norm_x)
                    .unwrap_or(0.0);
                self.jump_to_page_transient(self.active_slot, page_idx, hit_x, norm_y);
            }
            PickerPayload::Bookmark(bm)
                if active_path.as_deref() == Some(bm.target_path.as_path()) =>
            {
                picker.preview_moved = true;
                self.jump_to_page_transient(self.active_slot, bm.page, bm.norm_x, bm.norm_y);
            }
            _ => {}
        }
    }

    /// Restore the pre-preview anchor/page if live preview moved it and the buffer
    /// still matches. Returns whether the restore happened.
    fn restore_picker_preview(&mut self, picker: &PickerState) -> bool {
        if !picker.preview_moved {
            return false;
        }
        let Some((original_buffer_id, original_anchor, original_page)) = picker.pre_preview_state
        else {
            return false;
        };
        let pane = self.active_pane_mut();
        if pane.buffer_id != original_buffer_id {
            return false;
        }
        pane.anchor = original_anchor;
        pane.active_page = original_page;
        true
    }

    pub fn close_picker_and_restore(&mut self) {
        let Some(picker) = self.overlays.picker.take() else {
            return;
        };
        if picker.source == PickerSource::Password {
            self.passwords.request = None;
        }
        if picker.source.is_search() {
            self.clear_search();
        }
        if self.restore_picker_preview(&picker) {
            let pane = self.active_pane_mut();
            pane.just_jumped = true;
            pane.stop_smooth_scroll();
            self.schedule_renders_for_slot(self.active_slot);
        }
    }

    pub fn commit_picker(&mut self, secondary_action: bool) {
        if self
            .overlays
            .picker
            .as_ref()
            .is_some_and(|p| p.source == PickerSource::Password)
        {
            let password = self.overlays.picker.as_ref().map(|p| p.query.clone());
            self.submit_password(password.unwrap_or_default());
            return;
        }
        let Some(picker) = self.overlays.picker.take() else {
            return;
        };

        // Restore pre-preview state before the committed jump (or early exit) so
        // live-preview scroll is never stranded.
        self.restore_picker_preview(&picker);

        if picker.source.is_search() {
            let trimmed = picker.query.trim().to_string();
            let backward = picker.source.is_search_backward();
            let same_query = !trimmed.is_empty() && trimmed == self.search.state.query;
            if (picker.selected_candidate().is_none() || !same_query) && !trimmed.is_empty() {
                self.start_search_with_options(trimmed, backward, true);
                return;
            }
        }

        let Some(candidate) = picker.selected_candidate().cloned() else {
            return;
        };

        let target_slot = if secondary_action
            && matches!(
                candidate.payload,
                PickerPayload::Buffer(_)
                    | PickerPayload::RecentFile(_)
                    | PickerPayload::Library
                    | PickerPayload::Welcome
            ) {
            if !self.layout.is_dual() {
                self.split_active();
                SplitSlot::Secondary
            } else {
                let other = match self.active_slot {
                    SplitSlot::Primary => SplitSlot::Secondary,
                    SplitSlot::Secondary => SplitSlot::Primary,
                };
                self.active_slot = other;
                other
            }
        } else {
            self.active_slot
        };

        match candidate.payload {
            PickerPayload::Command {
                invocation,
                record_ex_mru,
            } => {
                if let Some(ex) = record_ex_mru {
                    self.record_ex_mru(ex);
                }
                self.enqueue_command(invocation);
                self.process_commands();
            }
            PickerPayload::Goto {
                page_idx,
                norm_y,
                record_ex_mru,
            } => {
                if let Some(ex) = record_ex_mru {
                    self.record_ex_mru(ex);
                }
                self.jump_to_page(target_slot, page_idx, norm_y, true);
            }
            PickerPayload::Buffer(buffer_id) => {
                if let Some(buffer) = self.buffers.get(buffer_id) {
                    let path = buffer.path.clone();
                    if let Err(err) = self.open_path_in_slot_with_prompt(&path, target_slot, None) {
                        tracing::error!(path = %path.display(), ?target_slot, %err, "picker buffer switch failed");
                        self.toast_error("Buffer switch failed", err.to_string());
                    }
                }
            }
            PickerPayload::Library => {
                self.open_library_in_slot(target_slot);
            }
            PickerPayload::Welcome => {
                self.show_welcome_in_slot(target_slot);
            }
            PickerPayload::RecentFile(path) => {
                if let Err(err) = self.open_path_on_worker_in_slot(&path, target_slot) {
                    tracing::error!(path = %path.display(), ?target_slot, %err, "picker recent file open failed");
                    self.toast_error("Open failed", err.to_string());
                }
            }
            PickerPayload::Toc { page_idx, norm_y } => {
                self.jump_to_page(self.active_slot, page_idx, norm_y, true);
            }
            PickerPayload::Bookmark(bm) => {
                self.jump_to_bookmark_entry(&bm);
            }
            PickerPayload::SearchHit {
                page_idx,
                norm_y,
                hit_idx,
            } => {
                if self.active_pane().buffer_id == self.search.state.buffer_id {
                    self.search.state.active_hit = Some(hit_idx);
                    self.cmd.input_router.has_search_or_selection = true;
                    let hit_x = self
                        .search
                        .state
                        .hits
                        .get(hit_idx)
                        .map(|h| h.norm_x)
                        .unwrap_or(0.0);
                    self.jump_to_page_xy(self.active_slot, page_idx, hit_x, norm_y, true);
                }
            }
            PickerPayload::Yank(text) => {
                let yank_chars = text.chars().count();
                self.pending_effects
                    .push(EngineEffect::CopyToClipboard(text));
                self.toast_ok("Copied yank item", format!("{yank_chars} chars"));
            }
            PickerPayload::TtsVoice(voice) => {
                self.tts_set_voice(voice);
            }
            PickerPayload::Highlight(entry) => {
                let ny = entry.rects.first().map(|r| r[1]).unwrap_or(0.0);
                let slot = self.active_slot;
                let same_doc = self
                    .active_pane()
                    .buffer_id
                    .and_then(|id| self.buffers.get(id))
                    .is_some_and(|b| b.path == entry.doc_path);
                if same_doc {
                    self.jump_to_page(slot, entry.page, ny, true);
                } else {
                    match self.open_path_in_slot_auto(&entry.doc_path, slot) {
                        Ok(()) => {
                            let pane_id = self.layout.active_pane(slot).id;
                            if self.pane_has_pending_open(pane_id) {
                                self.set_pending_page_spec(slot, (entry.page + 1).to_string());
                            } else {
                                self.jump_to_page(slot, entry.page, ny, true);
                            }
                        }
                        Err(err) => {
                            tracing::error!(path = %entry.doc_path.display(), %err, "failed to open highlight document");
                            self.toast_error("Open failed", err.to_string());
                        }
                    }
                }
            }
            PickerPayload::Dict(title) => {
                if secondary_action {
                    self.cmd_remove_dict(&title);
                } else {
                    self.cmd_toggle_dict(&title);
                }
            }
            PickerPayload::Workspace(name) => {
                if secondary_action {
                    self.workspace_delete(&name);
                } else {
                    self.workspace_load(&name);
                }
            }
            PickerPayload::Theme(name) => {
                self.config.raw.theme.name = name.clone();
                let user_theme_path = self
                    .xdg
                    .config_dir
                    .join("themes")
                    .join(format!("{name}.toml"));
                let theme_raw = std::fs::read_to_string(&user_theme_path)
                    .ok()
                    .or_else(|| crate::config::theme::builtin_theme_toml(&name).map(str::to_owned));
                if let Some(raw) = theme_raw {
                    match toml::from_str::<crate::config::Base16ThemeRaw>(&raw) {
                        Ok(parsed) => {
                            self.config.raw.theme.palette = parsed.clone();
                            self.config.palette = crate::config::ThemePalette::from_raw(&parsed);
                        }
                        Err(err) => {
                            tracing::warn!(theme = %name, %err, "failed to parse theme TOML");
                        }
                    }
                }
                tracing::info!(theme = %name, "switched theme");
                self.toast_ok("Theme switched", name);
            }
            PickerPayload::Keymap(inv) => {
                self.enqueue_command(inv);
                self.process_commands();
            }
            PickerPayload::LibraryItem { key } => {
                self.open_library_item_by_key(&key, secondary_action);
            }
        }
    }

    pub(super) fn record_ex_mru(&mut self, token: String) {
        if let Some(cmd) = token.split_whitespace().next() {
            let now = self.clock.unix_secs();
            let entry = self
                .user
                .command_frecency
                .entry(cmd.to_owned())
                .or_insert((0, now));
            entry.0 = entry.0.saturating_add(1);
            entry.1 = now;
            if let Some(store) = &self.store {
                store.record_command_frecency(cmd.to_owned(), now);
            }
        }
        self.user.mru_ex_commands.retain(|s| s != &token);
        self.user.mru_ex_commands.insert(0, token);
        if self.user.mru_ex_commands.len() > 50 {
            self.user.mru_ex_commands.truncate(50);
        }
    }
}
