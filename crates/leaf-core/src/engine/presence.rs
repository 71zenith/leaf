use super::*;

impl AppState {
    pub(super) fn reload_discord_worker(&mut self) {
        if let Some(mut old) = self.discord.take() {
            old.shutdown();
        }
        if self.config.raw.discord.enabled {
            self.discord = DiscordWorker::spawn(&self.config.raw.discord.client_id);
        }
        self.sync_discord_immediate();
    }

    fn build_discord_snapshot(&mut self) -> PresenceSnapshot {
        let (is_library, active_page, buffer_id) = {
            let pane = self.active_pane();
            (pane.is_library(), pane.active_page, pane.buffer_id)
        };
        if is_library {
            self.discord_session_doc = None;
            return PresenceSnapshot::Library;
        }
        let Some(buffer_id) = buffer_id else {
            self.discord_session_doc = None;
            return PresenceSnapshot::Empty;
        };
        let Some((file_path, title, format, total_pages, chapter)) =
            self.buffers.get(buffer_id).map(|buffer| {
                (
                    buffer.path.clone(),
                    buffer.title.clone(),
                    buffer.format,
                    buffer.page_count().max(1) as u32,
                    crate::buffer::chapter_for_page(&buffer.toc, active_page)
                        .map(|t| t.title.clone()),
                )
            })
        else {
            self.discord_session_doc = None;
            return PresenceSnapshot::Empty;
        };
        if self.config.is_discord_private(&file_path) {
            return PresenceSnapshot::Empty;
        }
        let session_start_ts = match &self.discord_session_doc {
            Some((p, ts)) if p == &file_path => *ts,
            _ => {
                let ts = now_unix_secs();
                self.discord_session_doc = Some((file_path.clone(), ts));
                ts
            }
        };
        let page_1based = (active_page + 1).min(total_pages);
        let pct = ((page_1based as f32 / total_pages as f32) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8;
        PresenceSnapshot::Document {
            file_path,
            title,
            format,
            chapter,
            page_1based,
            total_pages,
            pct,
            session_start_ts,
        }
    }

    pub fn sync_discord_immediate(&mut self) {
        self.discord_debounce_seq = self.discord_debounce_seq.wrapping_add(1);
        let snap = self.build_discord_snapshot();
        if let Some(worker) = &self.discord {
            if let Some(payload) = format_presence_payload(&snap, &self.config.raw.discord) {
                worker.update(payload);
            } else {
                worker.clear();
            }
        }
    }

    pub fn schedule_discord_debounce(&mut self) {
        if self.discord.is_none() || !self.config.raw.discord.enabled {
            return;
        }
        let is_private_or_empty = match self.active_buffer() {
            Some(buffer) => self.config.is_discord_private(&buffer.path),
            None => true,
        };
        if is_private_or_empty {
            self.sync_discord_immediate();
            return;
        }
        self.discord_debounce_seq = self.discord_debounce_seq.wrapping_add(1);
        let seq = self.discord_debounce_seq;
        let delay_secs = self.config.raw.discord.debounce_secs.max(1);
        self.pending_effects
            .push(EngineEffect::ScheduleDiscordDebounce { seq, delay_secs });
    }

    pub fn on_discord_debounce_timer(&mut self, seq: u64) {
        if seq == self.discord_debounce_seq {
            self.sync_discord_immediate();
        }
    }

    fn visible_pages_for_slot(&self, slot: SplitSlot) -> SmallVec<[usize; 2]> {
        let mut pages = SmallVec::new();
        let pane = self.layout.active_pane(slot);
        let Some(buffer_id) = pane.buffer_id else {
            return pages;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return pages;
        };
        let view = pane.effective_view();
        let rows = build_spread_rows_cached(
            buffer.id,
            buffer.sizes_version,
            &buffer.page_sizes,
            view.spread,
            view.spread_offset,
            view.direction,
        );
        if let Some(row) = rows.get(row_index_for_page(&rows, pane.active_page)) {
            for s in &row.slots {
                if pages.len() < 2 {
                    pages.push(s.page_idx as usize);
                }
            }
        }
        if pages.is_empty() && (pane.active_page as usize) < buffer.page_count() {
            pages.push(pane.active_page as usize);
        }
        pages
    }

    pub fn sync_analytics_for_active_pane(&mut self, is_sequential: bool) {
        let now = Instant::now();
        let now_unix = now_unix_secs();
        let pane = self.active_pane();
        let pane_id = pane.id;
        let Some(buffer_id) = pane.buffer_id else {
            self.analytics
                .clear_active_pane(now, now_unix, self.store.as_ref());
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            self.analytics
                .clear_active_pane(now, now_unix, self.store.as_ref());
            return;
        };
        let file_path = buffer.path.clone();
        let format = buffer.format;
        let ignored =
            !self.config.raw.analytics.enabled || self.config.is_analytics_ignored(&file_path);
        let pages = self.visible_pages_for_slot(self.active_slot);
        self.analytics.on_page_or_buffer_change_at(
            pane_id,
            file_path,
            format,
            pages,
            is_sequential,
            self.window_focused,
            ignored,
            now,
            now_unix,
            self.store.as_ref(),
        );
    }

    pub fn on_window_focus_change(&mut self, focused: bool) {
        self.window_focused = focused;
        self.analytics.on_focus_change_at(
            focused,
            Instant::now(),
            now_unix_secs(),
            self.store.as_ref(),
        );
    }
}
