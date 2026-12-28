use super::*;

impl AppState {
    pub fn start_search(&mut self, query: String) {
        let backward = self.search.state.backward;
        self.start_search_with_options(query, backward, false);
    }

    pub fn start_search_with_options(&mut self, query: String, backward: bool, pending_jump: bool) {
        self.search.state.generation += 1;
        let generation = self.search.state.generation;
        self.search
            .state
            .active_gen
            .store(generation, Ordering::Relaxed);
        let trimmed = crate::search::clamp_search_query(&query);
        self.search.state.query = trimmed.clone();
        self.search.state.buffer_id = None;
        self.search.state.hits.clear();
        self.search.state.active_hit = None;
        self.search.state.scanned_pages = 0;
        self.search.state.backward = backward;

        if trimmed.is_empty() {
            self.search.state.total_pages = 0;
            self.search.state.done = true;
            self.search.state.pending_jump = false;
            if let Some(picker) = &mut self.overlays.picker
                && picker.source.is_search()
            {
                picker.refresh_search_results(&[], None);
            }
            self.refresh_selection_or_search_flag();
            return;
        }

        let Some(buffer_id) = self.active_pane().buffer_id else {
            self.search.state.query.clear();
            self.search.state.total_pages = 0;
            self.search.state.done = true;
            self.search.state.pending_jump = false;
            self.refresh_selection_or_search_flag();
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            self.search.state.query.clear();
            self.search.state.pending_jump = false;
            self.refresh_selection_or_search_flag();
            return;
        };

        let case_sensitive =
            crate::search::is_query_case_sensitive(&trimmed, self.config.raw.search.case_mode);
        let max_hits = crate::config::constants::SEARCH_MAX_HITS;
        let total_pages = buffer.page_count();
        let start_page =
            (self.active_pane().active_page as usize).min(total_pages.saturating_sub(1));
        let job = SearchDocumentJob {
            buffer_id,
            generation: buffer_generation(buffer_id),
            reload_epoch: buffer.reload_epoch,
            search_gen: generation,
            active_search_gen: Arc::clone(&self.search.state.active_gen),
            path: buffer.path.clone(),
            format: buffer.format,
            query: trimmed,
            case_sensitive,
            whole_word: self.sel_vis.search_whole_word,
            max_hits,
            total_pages,
            start_page,
            cbz_remap: buffer.cbz_remap.clone(),
        };

        self.search.state.buffer_id = Some(buffer_id);
        self.search.state.total_pages = total_pages as u32;
        self.search.state.done = false;
        self.search.state.pending_jump = pending_jump;
        self.refresh_selection_or_search_flag();

        let note = self.search_picker_header_note();
        if let Some(picker) = &mut self.overlays.picker
            && picker.source.is_search()
        {
            picker.refresh_search_results(&[], note);
        }

        if let Some(mailbox) = self.worker_mailbox() {
            tracing::debug!(
                ?buffer_id,
                search_gen = generation,
                query_len = job.query.len(),
                backward,
                case_sensitive,
                whole_word = self.sel_vis.search_whole_word,
                total_pages,
                start_page,
                "enqueued document search job"
            );
            mailbox.enqueue_search_job(job);
        }
    }

    pub fn clear_search(&mut self) {
        // Invalidate any pending debounced search start.
        self.search.debounce_seq += 1;
        self.search.state.generation += 1;
        self.search
            .state
            .active_gen
            .store(self.search.state.generation, Ordering::Relaxed);
        self.search.state.query.clear();
        self.search.state.buffer_id = None;
        self.search.state.hits.clear();
        self.search.state.active_hit = None;
        self.search.state.scanned_pages = 0;
        self.search.state.total_pages = 0;
        self.search.state.done = true;
        self.search.state.backward = false;
        self.search.state.pending_jump = false;
        self.refresh_selection_or_search_flag();
    }

    /// Debounce expiry: start the scan only for the latest seq and while the
    /// Search picker is open.
    pub fn on_search_debounce_timer(&mut self, seq: u64) {
        if seq != self.search.debounce_seq {
            return;
        }
        let Some(picker) = &self.overlays.picker else {
            return;
        };
        if !picker.source.is_search() {
            return;
        }
        let backward = picker.source.is_search_backward();
        let query = picker.query.clone();
        if query.trim().chars().count() < 2 {
            return;
        }
        self.start_search_with_options(query, backward, false);
    }

    pub fn clear_search_and_selection(&mut self) {
        self.clear_search();
        self.sel_vis.selection = None;
        if let Some(lib) = self.active_pane_mut().library_mut()
            && !lib.filter_query.is_empty()
        {
            let pid = self.active_pane().id;
            if let Some(l) = self.active_pane_mut().library_mut() {
                l.clear_filter();
            }
            self.request_visible_covers_for_pane_id(pid);
        }
        self.refresh_selection_or_search_flag();
    }

    pub(super) fn refresh_selection_or_search_flag(&mut self) {
        let lib_filter_active = self
            .active_pane()
            .library()
            .is_some_and(|l| !l.filter_query.is_empty());
        self.cmd.input_router.has_search_or_selection = self.sel_vis.selection.is_some()
            || self
                .sel_vis
                .visual
                .as_ref()
                .is_some_and(|v| v.has_selection())
            || !self.search.state.query.trim().is_empty()
            || lib_filter_active;
    }

    pub fn step_search(&mut self, forward: bool) {
        // Hits belong to the buffer the search started in; focus/swap/jumplist
        // switches can change the active buffer without clearing search, so never
        // jump on another buffer's hits.
        if self.search.state.buffer_id.is_some()
            && self.search.state.buffer_id != self.active_pane().buffer_id
        {
            tracing::debug!(
                search_buffer = ?self.search.state.buffer_id,
                active_buffer = ?self.active_pane().buffer_id,
                "clearing stale search belonging to another buffer"
            );
            self.clear_search();
            return;
        }
        let effective_forward = if self.search.state.backward {
            !forward
        } else {
            forward
        };
        let wrap = self.config.raw.search.wrap;
        let pane = self.active_pane();
        let cur_p = pane.anchor.anchor_page;
        let (cur_x, cur_y) = self.page_norm_for_anchor(self.active_slot);
        let Some((idx, wrapped)) =
            self.search
                .state
                .step_relative_with_wrap(cur_p, cur_y, cur_x, effective_forward, wrap)
        else {
            if !self.search.state.hits.is_empty() {
                self.toast_info(
                    "Search",
                    if effective_forward {
                        "No further matches below"
                    } else {
                        "No further matches above"
                    },
                );
            }
            return;
        };
        if let Some(hit) = self.search.state.hits.get(idx).cloned() {
            self.jump_to_page_xy(self.active_slot, hit.page_idx, hit.norm_x, hit.norm_y, true);
        }
        if wrapped {
            self.toast_info(
                "Search wrapped",
                if effective_forward {
                    "Wrapped around to first match"
                } else {
                    "Wrapped around to last match"
                },
            );
        }
    }
}
