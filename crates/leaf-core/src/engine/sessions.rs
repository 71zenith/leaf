use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

use super::*;

/// Active reading/focus session tracked via `Clock` (zero idle polling).
#[derive(Debug, Clone)]
pub struct ReadingSession {
    pub started_at: Instant,
    /// When paused, holds the `Instant` pause began so elapsed time stays frozen.
    pub paused_at: Option<Instant>,
    /// Elapsed seconds accumulated prior to the current active segment.
    pub accumulated_secs: u64,
    /// Optional focus/Pomodoro countdown target in seconds.
    pub target_secs: Option<u64>,
    pub pages_read: HashSet<(PathBuf, u32)>,
    pub completed_notified: bool,
}

fn session_elapsed_secs(sess: &ReadingSession, now: Instant) -> u64 {
    if sess.paused_at.is_some() {
        sess.accumulated_secs
    } else {
        sess.accumulated_secs
            .saturating_add(now.saturating_duration_since(sess.started_at).as_secs())
    }
}

impl AppState {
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
            paused_at: None,
            accumulated_secs: 0,
            target_secs,
            pages_read,
            completed_notified: false,
        });
        let msg = match target_mins.filter(|&m| m > 0) {
            Some(m) => format!("{m}m focus timer started"),
            None => "Tracking reading time and pages".to_owned(),
        };
        tracing::info!(target_mins = ?target_mins, "reading session started");
        self.toast_ok("Reading session started", msg);
    }

    pub fn session_pause_toggle(&mut self) {
        let now = self.clock.now();
        let Some(sess) = &mut self.reading_session else {
            self.toast_info("No active session", "Start one with :session.toggle [mins]");
            return;
        };
        if sess.paused_at.take().is_some() {
            sess.started_at = now;
            tracing::info!("reading session resumed");
            self.toast_ok("Reading session resumed", "");
        } else {
            sess.accumulated_secs = sess
                .accumulated_secs
                .saturating_add(now.saturating_duration_since(sess.started_at).as_secs());
            sess.paused_at = Some(now);
            tracing::info!(
                elapsed_secs = sess.accumulated_secs,
                "reading session paused"
            );
            self.toast_info("Reading session paused", "");
        }
    }

    pub fn session_stop(&mut self) {
        if !self.session_finish_and_persist(true) {
            self.toast_info("No active session", "Start one with :session.toggle [mins]");
        }
    }

    /// Persist the active session; shared by manual stop and auto-close on exit.
    pub(super) fn session_finish_and_persist(&mut self, notify: bool) -> bool {
        let Some(sess) = self.reading_session.take() else {
            return false;
        };
        let elapsed = session_elapsed_secs(&sess, self.clock.now());
        let mins = elapsed / 60;
        let secs = elapsed % 60;
        let pages = sess.pages_read.len();
        // Skip empty 0-second shutdown artifacts unless the user stopped manually.
        if notify || elapsed >= 5 || pages > 0 {
            tracing::info!(elapsed_secs = elapsed, pages, "persisting reading session");
            let ended_at = self.clock.unix_secs();
            let rec = crate::store::SessionRecord {
                started_at: ended_at.saturating_sub(elapsed as i64),
                ended_at,
                duration_sec: elapsed,
                pages_read: pages as u32,
            };
            self.user.session_history.insert(0, rec.clone());
            if self.user.session_history.len() > 5000 {
                self.user.session_history.truncate(5000);
            }
            if let Some(store) = &self.store {
                store.record_session(rec);
            }
        }
        if notify {
            self.toast_ok(
                "Reading session ended",
                format!("{mins}m {secs:02}s · {pages} pages"),
            );
        }
        true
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
                && session_elapsed_secs(sess, now) >= target
            {
                sess.completed_notified = true;
                just_completed = true;
            }
        }
        if just_completed {
            tracing::info!("focus reading session target reached");
            self.toast_ok("Focus session complete", "Target reading time reached");
        }
    }

    /// Fire the focus-session completion toast as soon as the countdown hits zero,
    /// even if the user hasn't turned a page.
    pub fn session_check_target_reached(&mut self) {
        let now = self.clock.now();
        let mut just_completed = false;
        if let Some(sess) = &mut self.reading_session
            && sess.paused_at.is_none()
            && let Some(target) = sess.target_secs
            && !sess.completed_notified
            && session_elapsed_secs(sess, now) >= target
        {
            sess.completed_notified = true;
            just_completed = true;
        }
        if just_completed {
            tracing::info!("focus reading session target reached");
            self.toast_ok("Focus session complete", "Target reading time reached");
        }
    }

    /// True while a live timer needs a 1-second UI redraw tick (running reading
    /// session or armed TTS sleep timer).
    pub fn needs_second_tick(&self) -> bool {
        self.reading_session
            .as_ref()
            .is_some_and(|s| s.paused_at.is_none())
            || self.tts.state.sleep_deadline.is_some()
    }

    pub fn session_status_label(&self) -> Option<String> {
        let sess = self.reading_session.as_ref()?;
        if sess.paused_at.is_some() {
            return Some("SESS PAUSED".to_owned());
        }
        let elapsed = session_elapsed_secs(sess, self.clock.now());
        if let Some(target) = sess.target_secs {
            let rem = target.saturating_sub(elapsed);
            if rem == 0 {
                Some("SESS DONE".to_owned())
            } else {
                Some(format!(
                    "SESS {}",
                    crate::analytics::format_duration_compact(rem)
                ))
            }
        } else {
            Some(format!(
                "SESS {}",
                crate::analytics::format_duration_compact(elapsed)
            ))
        }
    }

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
        use crate::float::StatsSection;
        let mut sections: Vec<StatsSection> = Vec::new();
        let mut cur_secs = 0u64;
        let mut cur_pages = 0u32;

        if let Some(sess) = &self.reading_session {
            cur_secs = session_elapsed_secs(sess, self.clock.now());
            cur_pages = sess.pages_read.len() as u32;
            let pace = if cur_secs >= 30 && cur_pages > 0 {
                format!("{:.1} p/hr", cur_pages as f64 * 3600.0 / cur_secs as f64)
            } else {
                "—".to_owned()
            };
            let mut rows = vec![
                (
                    "Elapsed".to_owned(),
                    crate::analytics::format_duration_compact(cur_secs),
                ),
                ("Pages".to_owned(), format!("{cur_pages} unique")),
                ("Pace".to_owned(), pace),
            ];
            if let Some(target) = sess.target_secs {
                let rem = target.saturating_sub(cur_secs);
                rows.push((
                    "Remaining".to_owned(),
                    crate::analytics::format_duration_compact(rem),
                ));
            }
            sections.push(StatsSection {
                title: "CURRENT SESSION",
                rows,
            });
        }

        let hist_secs: u64 = self
            .user
            .session_history
            .iter()
            .map(|s| s.duration_sec)
            .sum();
        let hist_pages: u32 = self.user.session_history.iter().map(|s| s.pages_read).sum();
        let total_secs = hist_secs + cur_secs;
        let total_pages = hist_pages + cur_pages;
        let avg_pace = if total_secs >= 60 && total_pages > 0 {
            format!(
                "{:.1} p/hr",
                total_pages as f64 * 3600.0 / total_secs as f64
            )
        } else {
            "—".to_owned()
        };
        sections.push(StatsSection {
            title: "ALL-TIME TOTALS",
            rows: vec![
                (
                    "Sessions".to_owned(),
                    (self.user.session_history.len() + usize::from(self.reading_session.is_some()))
                        .to_string(),
                ),
                (
                    "Time".to_owned(),
                    format!("{}h {:02}m", total_secs / 3600, (total_secs % 3600) / 60),
                ),
                ("Pages".to_owned(), total_pages.to_string()),
                ("Avg pace".to_owned(), avg_pace),
            ],
        });

        if !self.user.session_history.is_empty() {
            let rows = self
                .user
                .session_history
                .iter()
                .take(6)
                .enumerate()
                .map(|(i, rec)| {
                    (
                        format!("#{} · {} pages", i + 1, rec.pages_read),
                        crate::analytics::format_duration_compact(rec.duration_sec),
                    )
                })
                .collect();
            sections.push(StatsSection {
                title: "RECENT",
                rows,
            });
        }

        let pane = self.active_pane();
        let (vw, vh) = pane.last_viewport;
        let preferred_w = 360.0;
        let preferred_h = 360.0;
        self.overlays.float = Some(FloatSurfaceState {
            pane_id: pane.id,
            tier: FloatTier::Focused,
            anchor_pane_rect: [
                ((vw - preferred_w).max(16.0)) * 0.5,
                (vh * 0.22).max(16.0),
                preferred_w,
                20.0,
            ],
            preferred_w,
            preferred_h,
            hover_seq: self.overlays.hover_grace_seq,
            pointer_over_link: false,
            pointer_over_card: false,
            payload: FloatPayload::StatsCard {
                title: "Reading Stats".to_owned(),
                sections,
                scroll_line: 0,
                session_active: self.reading_session.is_some(),
                session_paused: self
                    .reading_session
                    .as_ref()
                    .is_some_and(|s| s.paused_at.is_some()),
            },
        });
    }
}
