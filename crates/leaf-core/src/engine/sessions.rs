use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

use super::*;

/// Active reading/focus session tracked via `Clock` (zero idle polling).
#[derive(Debug, Clone)]
pub struct ReadingSession {
    pub started_at: Instant,
    /// Optional focus/Pomodoro countdown target in seconds.
    pub target_secs: Option<u64>,
    pub pages_read: HashSet<(PathBuf, u32)>,
    pub completed_notified: bool,
}

/// Difference category for Smart Document Diff overlays in Dual Split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Changed,
    OnlyHere,
}

impl AppState {
    // -------------------------------------------------------------------------
    // Reading sessions (focus timer + session stats)
    // -------------------------------------------------------------------------

    pub fn session_toggle(&mut self, target_mins: Option<u64>) {
        if self.reading_session.is_some() {
            self.session_stop();
        } else {
            self.session_start(target_mins);
        }
    }

    pub fn session_start(&mut self, target_mins: Option<u64>) {
        let now = self.clock.now();
        let target_secs = target_mins.filter(|&m| m > 0).map(|m| m.saturating_mul(60));
        let mut pages_read = HashSet::new();
        if let Some(buffer_id) = self.active_pane().buffer_id
            && let Some(buf) = self.buffers.get(buffer_id)
        {
            pages_read.insert((buf.path.clone(), self.active_pane().active_page));
        }
        self.reading_session = Some(ReadingSession {
            started_at: now,
            target_secs,
            pages_read,
            completed_notified: false,
        });
        let msg = match target_mins.filter(|&m| m > 0) {
            Some(m) => format!("{m}m focus timer started"),
            None => "Tracking reading time and pages".to_owned(),
        };
        self.push_toast(NotifySeverity::Ok, "Reading session started", msg);
    }

    pub fn session_stop(&mut self) {
        if !self.session_finish_and_persist(true) {
            self.push_toast(
                NotifySeverity::Info,
                "No active session",
                "Start one with :session.start [mins]",
            );
        }
    }

    /// Persist the active reading session (shared by manual stop and auto-close on exit).
    pub(super) fn session_finish_and_persist(&mut self, notify: bool) -> bool {
        let Some(sess) = self.reading_session.take() else {
            return false;
        };
        let elapsed = self
            .clock
            .now()
            .saturating_duration_since(sess.started_at)
            .as_secs();
        let mins = elapsed / 60;
        let secs = elapsed % 60;
        let pages = sess.pages_read.len();
        // Skip empty 0-second shutdown artifacts unless the user stopped manually.
        if notify || elapsed >= 5 || pages > 0 {
            let ended_at = self.clock.unix_secs();
            let rec = crate::store::SessionRecord {
                started_at: ended_at.saturating_sub(elapsed as i64),
                ended_at,
                duration_sec: elapsed,
                pages_read: pages as u32,
            };
            self.session_history.insert(0, rec.clone());
            if self.session_history.len() > 50 {
                self.session_history.truncate(50);
            }
            if let Some(store) = &self.store {
                store.record_session(rec);
            }
        }
        if notify {
            self.push_toast(
                NotifySeverity::Ok,
                "Reading session ended",
                format!("{mins}m {secs:02}s · {pages} pages"),
            );
        }
        true
    }

    pub fn session_show_history(&mut self) {
        if self.session_history.is_empty() {
            self.push_toast(
                NotifySeverity::Info,
                "No session history",
                "Completed sessions appear here after :session.stop",
            );
            return;
        }
        let total_secs: u64 = self.session_history.iter().map(|s| s.duration_sec).sum();
        let total_pages: u32 = self.session_history.iter().map(|s| s.pages_read).sum();
        let mut lines = vec![format!(
            "Total: {}m · {} pages ({} sessions)",
            total_secs / 60,
            total_pages,
            self.session_history.len()
        )];
        lines.push("—".to_owned());
        for (i, rec) in self.session_history.iter().take(12).enumerate() {
            lines.push(format!(
                "#{:<2} {:>3}m {:02}s · {:>3} pages",
                i + 1,
                rec.duration_sec / 60,
                rec.duration_sec % 60,
                rec.pages_read
            ));
        }
        self.open_centered_text_card("Session History".to_owned(), lines.join("\n"), 360.0, 280.0);
    }

    pub fn session_record_current_page(&mut self) {
        let Some(buffer_id) = self.active_pane().buffer_id else {
            return;
        };
        let Some(path) = self.buffers.get(buffer_id).map(|b| b.path.clone()) else {
            return;
        };
        let page = self.active_pane().active_page;
        let now = self.clock.now();
        let mut just_completed = false;
        if let Some(sess) = &mut self.reading_session {
            sess.pages_read.insert((path, page));
            if let Some(target) = sess.target_secs
                && !sess.completed_notified
                && now.saturating_duration_since(sess.started_at).as_secs() >= target
            {
                sess.completed_notified = true;
                just_completed = true;
            }
        }
        if just_completed {
            self.push_toast(
                NotifySeverity::Ok,
                "Focus session complete",
                "Target reading time reached",
            );
        }
    }

    pub fn session_status_label(&self) -> Option<String> {
        let sess = self.reading_session.as_ref()?;
        let elapsed = self
            .clock
            .now()
            .saturating_duration_since(sess.started_at)
            .as_secs();
        if let Some(target) = sess.target_secs {
            let rem = target.saturating_sub(elapsed);
            if rem == 0 {
                Some("SESS DONE".to_owned())
            } else {
                Some(format!("SESS {}m", rem.div_ceil(60)))
            }
        } else {
            Some(format!("SESS {}m", elapsed / 60))
        }
    }

    /// Unified statusline readout combining the active reading session timer
    /// and estimated time remaining from local pace tracking.
    pub fn statusline_session_and_eta(&self, buffer: &Buffer, active_page: u32) -> Option<String> {
        let mut parts = Vec::with_capacity(2);
        if let Some(sess) = self.session_status_label() {
            parts.push(sess);
        }
        if self.config.raw.session.enabled
            && self.config.raw.session.statusline_eta
            && !self.config.is_analytics_ignored(&buffer.path)
            && let Some(eta) = self.analytics.statusline_eta(buffer, active_page)
        {
            parts.push(eta);
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    pub fn session_show_stats(&mut self) {
        let mut lines: Vec<String> = Vec::new();
        let mut cur_secs = 0u64;
        let mut cur_pages = 0u32;

        if let Some(sess) = &self.reading_session {
            cur_secs = self
                .clock
                .now()
                .saturating_duration_since(sess.started_at)
                .as_secs();
            cur_pages = sess.pages_read.len() as u32;
            let pace = if cur_secs >= 30 && cur_pages > 0 {
                format!(
                    "{:.1} pages/hr",
                    cur_pages as f64 * 3600.0 / cur_secs as f64
                )
            } else {
                "—".to_owned()
            };
            lines.push("CURRENT SESSION".to_owned());
            lines.push(format!(
                "  Elapsed    {}m {:02}s",
                cur_secs / 60,
                cur_secs % 60
            ));
            lines.push(format!("  Pages      {cur_pages} unique"));
            lines.push(format!("  Pace       {pace}"));
            if let Some(target) = sess.target_secs {
                let rem = target.saturating_sub(cur_secs);
                lines.push(format!("  Remaining  {}m {:02}s", rem / 60, rem % 60));
            }
            lines.push(String::new());
        }

        let hist_secs: u64 = self.session_history.iter().map(|s| s.duration_sec).sum();
        let hist_pages: u32 = self.session_history.iter().map(|s| s.pages_read).sum();
        let total_secs = hist_secs + cur_secs;
        let total_pages = hist_pages + cur_pages;
        let avg_pace = if total_secs >= 60 && total_pages > 0 {
            format!(
                "{:.1} pages/hr",
                total_pages as f64 * 3600.0 / total_secs as f64
            )
        } else {
            "—".to_owned()
        };
        lines.push("ALL-TIME TOTALS".to_owned());
        lines.push(format!(
            "  Sessions   {}",
            self.session_history.len() + usize::from(self.reading_session.is_some())
        ));
        lines.push(format!(
            "  Time       {}h {:02}m",
            total_secs / 3600,
            (total_secs % 3600) / 60
        ));
        lines.push(format!("  Pages      {total_pages}"));
        lines.push(format!("  Avg pace   {avg_pace}"));

        if !self.session_history.is_empty() {
            lines.push(String::new());
            lines.push("RECENT".to_owned());
            for (i, rec) in self.session_history.iter().take(6).enumerate() {
                lines.push(format!(
                    "  #{:<2} {:>3}m {:02}s · {:>3} pages",
                    i + 1,
                    rec.duration_sec / 60,
                    rec.duration_sec % 60,
                    rec.pages_read
                ));
            }
        }

        self.open_centered_text_card("Reading Stats".to_owned(), lines.join("\n"), 380.0, 340.0);
    }

    // -------------------------------------------------------------------------
    // Persistent workspaces / named sessions
    // -------------------------------------------------------------------------

    pub fn workspaces(&self) -> &std::collections::BTreeMap<String, crate::store::WorkspaceRecord> {
        &self.workspaces
    }

    pub fn workspace_save(&mut self, raw_name: &str) {
        let name = raw_name.trim();
        if name.is_empty() {
            self.push_toast(
                NotifySeverity::Warn,
                "Workspace name required",
                "Usage: :workspace.save <name>",
            );
            return;
        }
        let dual = self.layout.is_dual();
        let split_ratio = match &self.layout {
            SplitLayout::Dual { ratio, .. } => *ratio,
            SplitLayout::Single(_) => 0.5,
        };
        let active_is_secondary = self.active_slot == SplitSlot::Secondary;
        let slot_snapshot = |slot: SplitSlot| -> (Option<PathBuf>, u32) {
            let pane = self.layout.active_pane(slot);
            let path = pane
                .buffer_id
                .and_then(|bid| self.buffers.get(bid))
                .map(|b| b.path.clone());
            (path, pane.active_page)
        };
        let (primary_path, primary_page) = slot_snapshot(SplitSlot::Primary);
        let (secondary_path, secondary_page) = if dual {
            slot_snapshot(SplitSlot::Secondary)
        } else {
            (None, 0)
        };
        let record = crate::store::WorkspaceRecord {
            name: name.to_owned(),
            dual,
            split_ratio,
            active_is_secondary,
            primary_path,
            primary_page,
            secondary_path,
            secondary_page,
            updated_at: self.clock.unix_secs(),
        };
        self.workspaces.insert(name.to_owned(), record.clone());
        if let Some(store) = &self.store {
            store.save_workspace(record);
        }
        self.push_toast(NotifySeverity::Ok, "Workspace saved", format!("\"{name}\""));
    }

    pub fn workspace_load(&mut self, raw_name: &str) {
        let name = raw_name.trim();
        let Some(ws) = self.workspaces.get(name).cloned() else {
            self.push_toast(
                NotifySeverity::Warn,
                "Workspace not found",
                format!("No saved workspace \"{name}\""),
            );
            return;
        };
        if ws.dual {
            if !self.layout.is_dual() {
                self.split_active();
            }
            if let SplitLayout::Dual { ratio, .. } = &mut self.layout {
                *ratio = ws.split_ratio.clamp(0.15, 0.85);
            }
        } else if self.layout.is_dual() {
            self.active_slot = SplitSlot::Secondary;
            let mut effects = Vec::new();
            self.close_active_pane(&mut effects);
            self.pending_effects.extend(effects);
        }
        if let Some(path) = &ws.primary_path
            && self
                .open_path_in_slot_auto(path, SplitSlot::Primary)
                .is_ok()
        {
            self.jump_to_page(SplitSlot::Primary, ws.primary_page, 0.0, false);
        }
        if ws.dual
            && let Some(path) = &ws.secondary_path
            && self
                .open_path_in_slot_auto(path, SplitSlot::Secondary)
                .is_ok()
        {
            self.jump_to_page(SplitSlot::Secondary, ws.secondary_page, 0.0, false);
        }
        self.active_slot = if ws.dual && ws.active_is_secondary {
            SplitSlot::Secondary
        } else {
            SplitSlot::Primary
        };
        self.after_pane_switch();
        self.push_toast(
            NotifySeverity::Ok,
            "Workspace loaded",
            format!("\"{name}\""),
        );
    }

    pub fn workspace_delete(&mut self, raw_name: &str) {
        let name = raw_name.trim();
        if self.workspaces.remove(name).is_some() {
            if let Some(store) = &self.store {
                store.delete_workspace(name.to_owned());
            }
            self.push_toast(
                NotifySeverity::Info,
                "Workspace deleted",
                format!("\"{name}\""),
            );
        } else {
            self.push_toast(
                NotifySeverity::Warn,
                "Workspace not found",
                format!("No saved workspace \"{name}\""),
            );
        }
    }

    // -------------------------------------------------------------------------
    // Smart Document Diff (side-by-side in Dual Split)
    // -------------------------------------------------------------------------

    pub fn diff_active(&self) -> bool {
        self.diff_mode && self.layout.is_dual()
    }

    pub fn diff_toggle(&mut self) {
        if !self.layout.is_dual() {
            self.push_toast(
                NotifySeverity::Warn,
                "Diff requires Dual Split",
                "Open two documents side-by-side first (SPC w v)",
            );
            return;
        }
        self.diff_mode = !self.diff_mode;
        if self.diff_mode {
            self.sync_scroll = true;
            // Warm text for both active pages immediately so diff highlights show up.
            for slot in [SplitSlot::Primary, SplitSlot::Secondary] {
                if let Some(bid) = self.layout.active_pane(slot).buffer_id {
                    let page = self.layout.active_pane(slot).active_page;
                    let _ = self.ensure_page_text_arc(bid, page);
                }
            }
            self.push_toast(
                NotifySeverity::Ok,
                "Document diff ON",
                "Highlighting line differences across split panes (sync scroll enabled)",
            );
        } else {
            self.push_toast(NotifySeverity::Info, "Document diff OFF", "");
        }
    }

    /// Compute diff highlight rectangles for `pane_id` on `page_idx` by comparing
    /// normalized text lines against the sibling split pane's corresponding page.
    pub fn diff_rects_for_pane(&self, pane_id: PaneId, page_idx: u32) -> Vec<([f32; 4], DiffKind)> {
        if !self.diff_active() {
            return Vec::new();
        }
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return Vec::new();
        };
        let other_slot = match slot {
            SplitSlot::Primary => SplitSlot::Secondary,
            SplitSlot::Secondary => SplitSlot::Primary,
        };
        let pane = self.layout.active_pane(slot);
        let other = self.layout.active_pane(other_slot);
        let (Some(bid), Some(other_bid)) = (pane.buffer_id, other.buffer_id) else {
            return Vec::new();
        };
        let (Some(buf), Some(other_buf)) = (self.buffers.get(bid), self.buffers.get(other_bid))
        else {
            return Vec::new();
        };
        let page_key = buf.page_key(page_idx);
        let other_page = page_idx.min(other_buf.page_count().saturating_sub(1) as u32);
        let other_key = other_buf.page_key(other_page);
        let (Some(text_a), Some(text_b)) = (
            self.text_cache.peek(&page_key),
            self.text_cache.peek(&other_key),
        ) else {
            return Vec::new();
        };

        let lines_a = extract_diff_lines(text_a);
        let lines_b = extract_diff_lines(text_b);
        let set_b: HashSet<&str> = lines_b.iter().map(|(s, _)| s.as_str()).collect();

        let mut out = Vec::new();
        for (idx, (line_str, rect)) in lines_a.iter().enumerate() {
            if !set_b.contains(line_str.as_str()) {
                let kind = if lines_b.get(idx).is_some() {
                    DiffKind::Changed
                } else {
                    DiffKind::OnlyHere
                };
                out.push((*rect, kind));
            }
        }
        out
    }

    /// Jump to the next or previous page whose text differs between Primary and Secondary.
    pub fn diff_step_page(&mut self, forward: bool) {
        if !self.diff_active() {
            self.push_toast(
                NotifySeverity::Warn,
                "Diff not active",
                "Enable diff mode first (:diff.toggle)",
            );
            return;
        }
        let (Some(bid_a), Some(bid_b)) = (
            self.layout.active_pane(SplitSlot::Primary).buffer_id,
            self.layout.active_pane(SplitSlot::Secondary).buffer_id,
        ) else {
            return;
        };
        let max_pages = self
            .buffers
            .get(bid_a)
            .map(|b| b.page_count())
            .unwrap_or(0)
            .max(self.buffers.get(bid_b).map(|b| b.page_count()).unwrap_or(0));
        if max_pages <= 1 {
            return;
        }
        let cur = self.active_pane().active_page as usize;
        let scan: Vec<usize> = if forward {
            (cur + 1..max_pages).collect()
        } else {
            (0..cur).rev().collect()
        };
        for p in scan {
            let pa = p.min(
                self.buffers
                    .get(bid_a)
                    .map(|b| b.page_count().saturating_sub(1))
                    .unwrap_or(0),
            ) as u32;
            let pb = p.min(
                self.buffers
                    .get(bid_b)
                    .map(|b| b.page_count().saturating_sub(1))
                    .unwrap_or(0),
            ) as u32;
            let la = self
                .ensure_page_text_arc(bid_a, pa)
                .map(|t| extract_diff_lines(&t))
                .unwrap_or_default();
            let lb = self
                .ensure_page_text_arc(bid_b, pb)
                .map(|t| extract_diff_lines(&t))
                .unwrap_or_default();
            let differs =
                la.len() != lb.len() || la.iter().zip(lb.iter()).any(|((a, _), (b, _))| a != b);
            if differs {
                self.jump_to_page(SplitSlot::Primary, pa, 0.0, true);
                self.jump_to_page(SplitSlot::Secondary, pb, 0.0, true);
                return;
            }
        }
        self.push_toast(
            NotifySeverity::Info,
            "No more differences",
            if forward {
                "Reached end of document"
            } else {
                "Reached start of document"
            },
        );
    }
}

fn extract_diff_lines(text: &crate::text::PageTextData) -> Vec<(String, [f32; 4])> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.chars.len() {
        let key = (text.chars[i].block_idx, text.chars[i].line_idx);
        let mut j = i + 1;
        while j < text.chars.len() && (text.chars[j].block_idx, text.chars[j].line_idx) == key {
            j += 1;
        }
        let line: String = text.chars[i..j]
            .iter()
            .map(|c| c.ch)
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !line.is_empty() {
            let rects = crate::text::merge_line_union_rects(&text.chars[i..j]);
            if let Some(&r) = rects.first() {
                out.push((line, r));
            }
        }
        i = j;
    }
    out
}
