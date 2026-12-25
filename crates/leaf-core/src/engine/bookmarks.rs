use super::*;

impl AppState {
    pub(super) fn on_mark_register_key(&mut self, reg: char) {
        let mode = self.mode();
        self.exit_submode_to_base();
        match mode {
            InputMode::MarkSet => self.set_bookmark(reg),
            InputMode::MarkJump => {
                if reg == '\'' || reg == '`' {
                    self.jump_back_in_active_pane();
                } else {
                    self.jump_bookmark(reg);
                }
            }
            _ => {}
        }
        self.sync_mode_for_active_pane();
    }

    pub fn set_bookmark(&mut self, reg: char) {
        if !is_valid_mark_register(reg) {
            self.push_toast(
                NotifySeverity::Warn,
                "Invalid mark",
                "Use a-z (local) or A-Z / 0-9 (global bookmark)",
            );
            return;
        }
        let (path, title, label, page, norm_y, norm_x) = {
            let pane = self.active_pane();
            let Some(buffer_id) = pane.buffer_id else {
                return;
            };
            let Some(buffer) = self.buffers.get(buffer_id) else {
                return;
            };
            let ch_label = buffer
                .chapter_title(pane.anchor.anchor_page)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Page {}", pane.anchor.anchor_page + 1));
            // Store page-relative fractions: jumps consume page-relative and convert,
            // so storing the row-relative anchor would double-apply slot offsets in spreads.
            let (page_norm_x, page_norm_y) = self.page_norm_for_anchor(self.active_slot);
            (
                buffer.path.clone(),
                buffer.title.clone(),
                ch_label,
                pane.anchor.anchor_page,
                page_norm_y,
                page_norm_x,
            )
        };
        let scope_path = is_local_register(reg).then(|| path.clone());
        let entry = BookmarkEntry {
            scope_path,
            register: reg,
            target_path: path,
            title,
            label,
            page,
            norm_y,
            norm_x,
            updated_at: self.clock.unix_secs(),
        };
        self.bookmarks.insert(entry.clone());
        if let Some(store) = &self.store {
            store.upsert_bookmark(entry);
        }
        let kind = if is_local_register(reg) {
            "Local bookmark"
        } else {
            "Global bookmark"
        };
        tracing::debug!(register = %reg, page = page + 1, kind, "bookmark set");
        self.push_toast(
            NotifySeverity::Ok,
            format!("{kind} '{reg}' set"),
            format!("p.{}", page + 1),
        );
    }

    pub(super) fn jump_bookmark(&mut self, reg: char) {
        if !is_valid_mark_register(reg) {
            self.push_toast(
                NotifySeverity::Warn,
                "Invalid mark",
                "Use a-z (local) or A-Z / 0-9 (global bookmark)",
            );
            return;
        }
        let active_path = self.active_buffer().map(|b| b.path.clone());
        let Some(entry) = self
            .bookmarks
            .get_for_doc(active_path.as_deref(), reg)
            .cloned()
        else {
            self.push_toast(
                NotifySeverity::Warn,
                format!("Mark '{reg}' not set"),
                "Press m <key> to save a bookmark",
            );
            return;
        };
        self.jump_to_bookmark_entry(&entry);
    }

    pub fn jump_to_bookmark_entry(&mut self, entry: &BookmarkEntry) {
        let cur_path = self.active_buffer().map(|b| b.path.clone());

        if cur_path.as_deref() == Some(entry.target_path.as_path()) {
            self.jump_to_page_xy(
                self.active_slot,
                entry.page,
                entry.norm_x,
                entry.norm_y,
                true,
            );
            return;
        }

        // Record current position before switching document so `C-o` can return across buffers.
        let origin_jump = {
            let pane = self.active_pane();
            pane.buffer_id.map(|buffer_id| {
                JumpTarget::document(
                    buffer_id,
                    pane.anchor.anchor_page,
                    None,
                    pane.anchor.norm_y,
                    pane.anchor.norm_x,
                )
            })
        };

        match self.open_path_in_slot_with_prompt(&entry.target_path, self.active_slot, None) {
            Ok(Some(_)) => {
                if let Some(origin) = origin_jump {
                    self.active_pane_mut().jumplist.push(origin);
                }
                self.jump_to_page_xy(
                    self.active_slot,
                    entry.page,
                    entry.norm_x,
                    entry.norm_y,
                    false,
                );
            }
            Ok(None) => {}
            Err(err) => {
                tracing::error!(path = %entry.target_path.display(), register = %entry.register, %err, "failed to open bookmark target");
                self.push_toast(
                    NotifySeverity::Error,
                    "Bookmark open failed",
                    err.to_string(),
                );
            }
        }
    }

    pub fn delete_bookmark(&mut self, reg: char) {
        if !is_valid_mark_register(reg) {
            return;
        }
        let active_path = self.active_buffer().map(|b| b.path.clone());
        let removed = if is_local_register(reg) {
            active_path.as_ref().and_then(|p| {
                let r = self.bookmarks.remove_local(p, reg);
                if r.is_some()
                    && let Some(store) = &self.store
                {
                    store.delete_bookmark(Some(p.clone()), reg);
                }
                r
            })
        } else {
            let r = self.bookmarks.remove_global(reg);
            if r.is_some()
                && let Some(store) = &self.store
            {
                store.delete_bookmark(None, reg);
            }
            r
        };
        if removed.is_some() {
            tracing::debug!(register = %reg, "bookmark deleted");
            self.push_toast(NotifySeverity::Ok, format!("Deleted mark '{reg}'"), "");
        } else {
            tracing::debug!(register = %reg, "bookmark delete requested for unset mark");
            self.push_toast(NotifySeverity::Warn, format!("Mark '{reg}' not set"), "");
        }
    }
}
