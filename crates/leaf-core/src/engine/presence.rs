use super::*;

impl AppState {
    pub(super) fn reload_discord_worker(&mut self) {
        if let Some(mut old) = self.discord.worker.take() {
            old.shutdown();
        }
        if self.config.raw.discord.enabled {
            let worker = DiscordWorker::spawn(&self.config.raw.discord.client_id);
            if worker.is_none() {
                tracing::warn!("failed to reload discord presence worker");
            } else {
                tracing::info!("reloaded discord presence worker");
            }
            self.discord.worker = worker;
        } else {
            tracing::debug!("discord presence worker disabled");
        }
        self.sync_discord_immediate();
    }

    fn build_discord_snapshot(&mut self) -> PresenceSnapshot {
        let (is_library, active_page, buffer_id) = {
            let pane = self.active_pane();
            (pane.is_library(), pane.active_page, pane.buffer_id)
        };
        if is_library {
            self.discord.session_doc = None;
            return PresenceSnapshot::Library;
        }
        let Some(buffer_id) = buffer_id else {
            self.discord.session_doc = None;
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
            self.discord.session_doc = None;
            return PresenceSnapshot::Empty;
        };
        if self.config.is_discord_private(&file_path) {
            return PresenceSnapshot::Empty;
        }
        let session_start_ts = match &self.discord.session_doc {
            Some((p, ts)) if p == &file_path => *ts,
            _ => {
                let ts = self.clock.unix_secs();
                self.discord.session_doc = Some((file_path.clone(), ts));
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
        self.discord.debounce_seq = self.discord.debounce_seq.wrapping_add(1);
        let snap = self.build_discord_snapshot();
        if let Some(worker) = &self.discord.worker {
            if let Some(payload) = format_presence_payload(&snap, &self.config.raw.discord) {
                worker.update(payload);
            } else {
                worker.clear();
            }
        }
    }

    pub fn schedule_discord_debounce(&mut self) {
        if self.discord.worker.is_none() || !self.config.raw.discord.enabled {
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
        self.discord.debounce_seq = self.discord.debounce_seq.wrapping_add(1);
        let seq = self.discord.debounce_seq;
        let delay_secs = self.config.raw.discord.debounce_secs.max(1);
        self.pending_effects
            .push(EngineEffect::ScheduleDiscordDebounce { seq, delay_secs });
    }

    pub fn on_discord_debounce_timer(&mut self, seq: u64) {
        if seq == self.discord.debounce_seq {
            self.sync_discord_immediate();
        }
    }

    fn visible_pages_for_slot(&self, slot: SplitSlot) -> SmallVec<[usize; 2]> {
        let mut pages = SmallVec::new();
        let Some(layout) = self.try_layout_for(slot) else {
            return pages;
        };
        // The renderer treats `active_row` as current, so match by `row_idx`: in
        // Paged mode `rows` holds only the visible row at index 0, not its global index.
        let row = layout
            .rows
            .iter()
            .find(|r| r.row_idx == layout.active_row)
            .or_else(|| layout.rows.first());
        if let Some(row) = row {
            for page in &row.pages {
                if pages.len() < 2 {
                    pages.push(page.page_idx as usize);
                }
            }
        }
        pages
    }

    pub fn sync_analytics_for_active_pane(&mut self, is_sequential: bool) {
        self.session_record_current_page();
        let now = self.clock.now();
        let now_unix = self.clock.unix_secs();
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
            !self.config.raw.session.enabled || self.config.is_analytics_ignored(&file_path);
        let pages = self.visible_pages_for_slot(self.active_slot);
        self.analytics.on_page_or_buffer_change_at(
            PageChange {
                pane_id,
                file_path,
                format,
                pages,
                is_sequential,
                window_focused: self.flags.window_focused,
                ignored,
            },
            now,
            now_unix,
            self.store.as_ref(),
        );
    }

    pub fn on_window_focus_change(&mut self, focused: bool) {
        tracing::trace!(focused, "window focus changed");
        self.flags.window_focused = focused;
        let now = self.clock.now();
        let now_unix = self.clock.unix_secs();
        self.analytics
            .on_focus_change_at(focused, now, now_unix, self.store.as_ref());
    }
}
