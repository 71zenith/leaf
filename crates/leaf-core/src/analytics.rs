use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use smallvec::SmallVec;

use crate::buffer::{Buffer, DocFormat, chapter_for_page};
use crate::pane::PaneId;
use crate::store::{PageDwellRecord, ReadingSessionRecord, StoreHandle};

pub const PACE_RING_CAP: usize = 30;
pub const PACE_CONFIDENCE_MIN_SAMPLES: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FormatDwellPolicy {
    pub min_dwell: f32,
    pub idle_cap: f32,
    pub tail_grace: f32,
}

impl FormatDwellPolicy {
    pub const fn for_format(format: DocFormat) -> Self {
        match format {
            DocFormat::Pdf => Self {
                min_dwell: 3.0,
                idle_cap: 180.0,
                tail_grace: 30.0,
            },
            DocFormat::Epub => Self {
                min_dwell: 3.0,
                idle_cap: 120.0,
                tail_grace: 20.0,
            },
            DocFormat::Cbz => Self {
                min_dwell: 1.5,
                idle_cap: 45.0,
                tail_grace: 10.0,
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActiveDwell {
    pub pane_id: PaneId,
    pub file_path: PathBuf,
    pub format: DocFormat,
    /// 1 page in single view, 2 pages in dual spread.
    pub pages: SmallVec<[usize; 2]>,
    pub last_input_at: Instant,
    pub accumulated_secs: f32,
    pub focused: bool,
    /// True only for +/-1 page or spread turns.
    pub is_sequential: bool,
    pub session_start_ts: i64,
    pub session_active_secs: f32,
    pub session_unique_pages_added: u32,
    pub session_seen_pages: HashSet<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HighDwellPage {
    pub page_idx: u32,
    pub physical_1based: u32,
    pub logical_label: Option<String>,
    pub chapter: Option<String>,
    pub total_secs: f32,
    pub multiplier: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActiveBookStats {
    pub title: String,
    pub covered_pages: usize,
    pub total_pages: usize,
    pub coverage_pct: f32,
    pub pace_secs: Option<f32>,
    pub sample_count: usize,
    pub chapter_eta: Option<String>,
    pub book_eta: Option<String>,
    pub focused_secs: u64,
    pub session_count: usize,
    pub high_dwell_pages: Vec<HighDwellPage>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GlobalStats {
    pub today_secs: u64,
    pub week_secs: u64,
    pub month_secs: u64,
    pub pdf_secs: u64,
    pub epub_secs: u64,
    pub cbz_secs: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnalyticsSnapshot {
    pub active_book: Option<ActiveBookStats>,
    pub global: GlobalStats,
}

/// 30-sample 15%-trimmed median pace (`samples.len() >= 5` confidence gate).
pub fn trimmed_median_pace(samples: &[f32]) -> Option<f32> {
    if samples.len() < PACE_CONFIDENCE_MIN_SAMPLES {
        return None;
    }
    let mut sorted: Vec<f32> = samples
        .iter()
        .copied()
        .filter(|s| s.is_finite() && *s > 0.0)
        .collect();
    if sorted.len() < PACE_CONFIDENCE_MIN_SAMPLES {
        return None;
    }
    sorted.sort_by(f32::total_cmp);
    let trim = ((sorted.len() as f32) * 0.15).floor() as usize;
    let lo = trim.min(sorted.len().saturating_sub(1));
    let hi = sorted.len().saturating_sub(trim).max(lo + 1);
    let slice = &sorted[lo..hi];
    if slice.is_empty() {
        return None;
    }
    let mid = slice.len() / 2;
    if slice.len().is_multiple_of(2) {
        Some((slice[mid - 1] + slice[mid]) * 0.5)
    } else {
        Some(slice[mid])
    }
}

pub fn format_duration_compact(total_secs: u64) -> String {
    if total_secs < 60 {
        return format!("{total_secs}s");
    }
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    if mins < 60 {
        if secs > 0 && mins < 10 {
            format!("{mins}m {secs}s")
        } else {
            format!("{mins}m")
        }
    } else {
        let hrs = mins / 60;
        let rem_m = mins % 60;
        if rem_m > 0 {
            format!("{hrs}h {rem_m}m")
        } else {
            format!("{hrs}h")
        }
    }
}

#[derive(Debug, Default)]
pub struct AnalyticsEngine {
    pub active: Option<ActiveDwell>,
    pub page_dwell: HashMap<PathBuf, HashMap<u32, PageDwellRecord>>,
    pub pace_samples: HashMap<PathBuf, Vec<f32>>,
    pub sessions: Vec<ReadingSessionRecord>,
}

impl AnalyticsEngine {
    pub fn hydrate(
        &mut self,
        dwells: Vec<PageDwellRecord>,
        sessions: Vec<ReadingSessionRecord>,
        pace_by_path: impl IntoIterator<Item = (PathBuf, Vec<f32>)>,
    ) {
        self.page_dwell.clear();
        for d in dwells {
            self.page_dwell
                .entry(d.file_path.clone())
                .or_default()
                .insert(d.page, d);
        }
        self.sessions = sessions;
        self.pace_samples.clear();
        for (p, mut s) in pace_by_path {
            if s.len() > PACE_RING_CAP {
                let drop_n = s.len() - PACE_RING_CAP;
                s.drain(0..drop_n);
            }
            self.pace_samples.insert(p, s);
        }
    }

    pub fn remove_doc(&mut self, path: &Path) {
        self.page_dwell.remove(path);
        self.pace_samples.remove(path);
        self.sessions.retain(|s| s.file_path != path);
        if self.active.as_ref().is_some_and(|a| a.file_path == path) {
            self.active = None;
        }
    }

    pub fn on_input_at(&mut self, now: Instant, now_unix: i64, store: Option<&StoreHandle>) {
        let Some(active) = &mut self.active else {
            return;
        };
        if !active.focused {
            active.last_input_at = now;
            return;
        }
        let policy = FormatDwellPolicy::for_format(active.format);
        let dt = now
            .saturating_duration_since(active.last_input_at)
            .as_secs_f32();
        active.last_input_at = now;

        if dt <= policy.idle_cap {
            active.accumulated_secs += dt;
            active.session_active_secs += dt;
        } else {
            // Idle gap exceeded: credit only tail_grace, close session, open a fresh session.
            active.accumulated_secs += policy.tail_grace;
            active.session_active_secs += policy.tail_grace;
            let closed_active = active.session_active_secs.round().max(0.0) as i64;
            let closed_start = active.session_start_ts;
            let path = active.file_path.clone();
            let fmt = active.format.as_str().to_owned();

            // Commit the pre-idle dwell before starting the fresh post-idle session.
            self.commit_active_page_dwell(now_unix, store, false);
            let closed_pages = self
                .active
                .as_ref()
                .map(|a| a.session_unique_pages_added)
                .unwrap_or(0);
            if closed_active >= policy.min_dwell.round() as i64 && closed_active > 0 {
                let rec = ReadingSessionRecord {
                    file_path: path,
                    format: fmt,
                    start_ts: closed_start,
                    end_ts: now_unix,
                    active_secs: closed_active,
                    unique_pages_added: closed_pages,
                };
                self.sessions.push(rec.clone());
                if let Some(st) = store {
                    st.record_session(rec);
                }
            }
            if let Some(a) = &mut self.active {
                a.accumulated_secs = 0.0;
                a.session_start_ts = now_unix;
                a.session_active_secs = 0.0;
                a.session_unique_pages_added = 0;
                a.session_seen_pages.clear();
                a.last_input_at = now;
            }
        }
    }

    pub fn on_focus_change_at(
        &mut self,
        focused: bool,
        now: Instant,
        now_unix: i64,
        store: Option<&StoreHandle>,
    ) {
        let Some(active) = &mut self.active else {
            return;
        };
        if !focused {
            if active.focused {
                let policy = FormatDwellPolicy::for_format(active.format);
                let dt = now
                    .saturating_duration_since(active.last_input_at)
                    .as_secs_f32()
                    .min(policy.idle_cap);
                active.accumulated_secs += dt;
                active.session_active_secs += dt;
                active.focused = false;
                active.last_input_at = now;
                // No pace sample on focus loss: the segment is cut by
                // window switching, not by a page turn, and sampling
                // it fragments one page's dwell into many short ones.
                self.commit_active_page_dwell(now_unix, store, false);
            }
        } else {
            active.focused = true;
            active.last_input_at = now;
            if active.session_active_secs == 0.0 {
                active.session_start_ts = now_unix;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_page_or_buffer_change_at(
        &mut self,
        pane_id: PaneId,
        file_path: PathBuf,
        format: DocFormat,
        pages: SmallVec<[usize; 2]>,
        is_sequential: bool,
        window_focused: bool,
        ignored: bool,
        now: Instant,
        now_unix: i64,
        store: Option<&StoreHandle>,
    ) {
        let already_active_same_pages = !ignored
            && self.active.as_ref().is_some_and(|a| {
                a.pane_id == pane_id && a.file_path == file_path && a.pages == pages
            });
        if already_active_same_pages {
            if self.active.as_ref().is_some_and(|a| a.focused) != window_focused {
                self.on_focus_change_at(window_focused, now, now_unix, store);
            } else {
                self.on_input_at(now, now_unix, store);
            }
            return;
        }

        // First, finalize accrued time on the outgoing ActiveDwell (keeping open session if same book).
        let same_book = self
            .active
            .as_ref()
            .is_some_and(|a| a.pane_id == pane_id && a.file_path == file_path);
        let prev_gap = self
            .active
            .as_ref()
            .map(|a| now.saturating_duration_since(a.last_input_at).as_secs_f32())
            .unwrap_or(0.0);

        if let Some(prev) = &mut self.active
            && prev.focused
        {
            let policy = FormatDwellPolicy::for_format(prev.format);
            if prev_gap <= policy.idle_cap {
                prev.accumulated_secs += prev_gap;
                prev.session_active_secs += prev_gap;
            } else {
                prev.accumulated_secs += policy.tail_grace;
                prev.session_active_secs += policy.tail_grace;
            }
            prev.last_input_at = now;
        }

        // Preserve session counters when continuing inside the same book, unless gap > idle_cap.
        let mut carried_session = None;
        if let Some(prev) = &self.active {
            let policy = FormatDwellPolicy::for_format(prev.format);
            // No pace sample when the gap exceeded idle_cap: accumulated
            // time then includes tail_grace instead of the real gap, which
            // would inflate the sample with idle time.
            let record_pace = prev.is_sequential && same_book && prev_gap <= policy.idle_cap;
            self.commit_active_page_dwell(now_unix, store, record_pace);
            if same_book && !ignored && prev_gap <= policy.idle_cap {
                if let Some(a) = &mut self.active {
                    carried_session = Some((
                        a.session_start_ts,
                        a.session_active_secs,
                        a.session_unique_pages_added,
                        std::mem::take(&mut a.session_seen_pages),
                    ));
                }
            } else {
                self.flush_active_session(now_unix, store);
            }
        }

        if ignored || pages.is_empty() {
            self.active = None;
            return;
        }

        let (start_ts, active_secs, uniq_added, seen_pages) =
            carried_session.unwrap_or_else(|| (now_unix, 0.0, 0, HashSet::new()));
        self.active = Some(ActiveDwell {
            pane_id,
            file_path,
            format,
            pages,
            last_input_at: now,
            accumulated_secs: 0.0,
            focused: window_focused,
            is_sequential,
            session_start_ts: start_ts,
            session_active_secs: active_secs,
            session_unique_pages_added: uniq_added,
            session_seen_pages: seen_pages,
        });
    }

    pub fn clear_active_pane(&mut self, now: Instant, now_unix: i64, store: Option<&StoreHandle>) {
        if let Some(prev) = &mut self.active
            && prev.focused
        {
            let policy = FormatDwellPolicy::for_format(prev.format);
            let dt = now
                .saturating_duration_since(prev.last_input_at)
                .as_secs_f32()
                .min(policy.idle_cap);
            prev.accumulated_secs += dt;
            prev.session_active_secs += dt;
            prev.last_input_at = now;
        }
        self.commit_active_page_dwell(now_unix, store, false);
        self.flush_active_session(now_unix, store);
        self.active = None;
    }

    pub fn flush_on_shutdown_at(
        &mut self,
        now: Instant,
        now_unix: i64,
        store: Option<&StoreHandle>,
    ) {
        self.clear_active_pane(now, now_unix, store);
    }

    fn commit_active_page_dwell(
        &mut self,
        now_unix: i64,
        store: Option<&StoreHandle>,
        allow_pace_sample: bool,
    ) {
        let Some(active) = &mut self.active else {
            return;
        };
        let policy = FormatDwellPolicy::for_format(active.format);
        if active.pages.is_empty() || active.accumulated_secs <= 0.0 {
            active.accumulated_secs = 0.0;
            return;
        }

        // Record partial shares even below min_dwell (B-LIB3): coverage is
        // gated downstream on cumulative total_secs >= min_dwell, so skim
        let total_dwell = active.accumulated_secs;
        let share = total_dwell / (active.pages.len() as f32);
        let path = active.file_path.clone();
        let pages = active.pages.clone();
        // Pace uses the dwell's arrival flag, not the departure transition.
        let pace_eligible = allow_pace_sample && active.is_sequential && share >= policy.min_dwell;
        active.accumulated_secs = 0.0;

        let doc_dwells = self.page_dwell.entry(path.clone()).or_default();
        for p_usize in &pages {
            let p = *p_usize as u32;
            let visit_delta = if active.session_seen_pages.insert(p) {
                1
            } else {
                0
            };
            let entry = doc_dwells.entry(p).or_insert_with(|| PageDwellRecord {
                file_path: path.clone(),
                page: p,
                total_secs: 0.0,
                visits: 0,
                last_ts: now_unix,
            });
            let was_covered = entry.total_secs >= policy.min_dwell;
            entry.total_secs += share;
            entry.visits += visit_delta;
            entry.last_ts = now_unix;
            if !was_covered && entry.total_secs >= policy.min_dwell {
                active.session_unique_pages_added += 1;
            }
            if let Some(st) = store {
                st.record_page_dwell(path.clone(), p, share, visit_delta, now_unix);
            }
        }

        if pace_eligible {
            let ring = self.pace_samples.entry(path.clone()).or_default();
            ring.push(share);
            if ring.len() > PACE_RING_CAP {
                let excess = ring.len() - PACE_RING_CAP;
                ring.drain(0..excess);
            }
            if let Some(st) = store {
                let json = serde_json::to_string(ring).unwrap_or_else(|_| "[]".to_owned());
                st.update_pace_samples(path, json);
            }
        }
    }

    fn flush_active_session(&mut self, now_unix: i64, store: Option<&StoreHandle>) {
        let Some(active) = &mut self.active else {
            return;
        };
        let policy = FormatDwellPolicy::for_format(active.format);
        let secs = active.session_active_secs.round().max(0.0) as i64;
        let unique_added = active.session_unique_pages_added;
        if secs > 0 && (secs as f32 >= policy.min_dwell || unique_added > 0) {
            let rec = ReadingSessionRecord {
                file_path: active.file_path.clone(),
                format: active.format.as_str().to_owned(),
                start_ts: active.session_start_ts,
                end_ts: now_unix.max(active.session_start_ts),
                active_secs: secs,
                unique_pages_added: unique_added,
            };
            self.sessions.push(rec.clone());
            if let Some(st) = store {
                st.record_session(rec);
            }
        }
        active.session_active_secs = 0.0;
        active.session_unique_pages_added = 0;
        active.session_start_ts = now_unix;
    }

    pub fn true_coverage_pages(&self, path: &Path, format: DocFormat) -> usize {
        let min_dwell = FormatDwellPolicy::for_format(format).min_dwell;
        self.page_dwell
            .get(path)
            .map(|pages| {
                pages
                    .values()
                    .filter(|rec| rec.total_secs >= min_dwell)
                    .count()
            })
            .unwrap_or(0)
    }

    /// Single-pass O(D) index returning covered page counts `[pdf, epub, cbz]` per canonical path.
    pub fn covered_pages_by_path(&self) -> HashMap<PathBuf, [usize; 3]> {
        let pdf_min = FormatDwellPolicy::for_format(DocFormat::Pdf).min_dwell;
        let epub_min = FormatDwellPolicy::for_format(DocFormat::Epub).min_dwell;
        let cbz_min = FormatDwellPolicy::for_format(DocFormat::Cbz).min_dwell;
        let mut out: HashMap<PathBuf, [usize; 3]> = HashMap::with_capacity(self.page_dwell.len());
        for (path, pages) in &self.page_dwell {
            let mut counts = [0usize; 3];
            for rec in pages.values() {
                if rec.total_secs >= pdf_min {
                    counts[0] += 1;
                }
                if rec.total_secs >= epub_min {
                    counts[1] += 1;
                }
                if rec.total_secs >= cbz_min {
                    counts[2] += 1;
                }
            }
            out.insert(path.clone(), counts);
        }
        out
    }

    pub fn pace_samples_for(&self, path: &Path) -> &[f32] {
        self.pace_samples
            .get(path)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn pace_for_book(&self, path: &Path) -> Option<f32> {
        self.pace_samples
            .get(path)
            .and_then(|s| trimmed_median_pace(s))
    }

    pub fn statusline_eta(&self, buf: &Buffer, active_page: u32) -> Option<String> {
        let pace = self.pace_for_book(&buf.path)?;
        let total = buf.page_count();
        if total == 0 {
            return None;
        }
        let cur = active_page as usize;
        if let Some(next_ch_page) = buf
            .toc
            .iter()
            .map(|t| t.page_idx as usize)
            .find(|&p| p > cur)
        {
            let rem_pages = next_ch_page.saturating_sub(cur) as f32;
            let secs = (rem_pages * pace).round().max(1.0) as u64;
            return Some(format!("~{} ch", format_duration_compact(secs)));
        }
        let rem_pages = total.saturating_sub(cur + 1) as f32;
        if rem_pages <= 0.0 {
            return None;
        }
        let secs = (rem_pages * pace).round().max(1.0) as u64;
        Some(format!("~{} left", format_duration_compact(secs)))
    }

    pub fn build_overlay_snapshot(
        &self,
        active_buf: Option<&Buffer>,
        active_page: u32,
        now_unix: i64,
    ) -> AnalyticsSnapshot {
        let mut global = GlobalStats::default();
        let day_cutoff = now_unix.saturating_sub(86_400);
        let week_cutoff = now_unix.saturating_sub(7 * 86_400);
        let month_cutoff = now_unix.saturating_sub(30 * 86_400);

        for s in &self.sessions {
            // Prorate by temporal overlap: a session adds only the
            // fraction of its span inside each window (was: all-or-
            // nothing on end_ts, inflating later windows).
            let secs = s.active_secs.max(0) as f64;
            let share_since = |cutoff: i64| -> u64 {
                if s.end_ts <= s.start_ts {
                    // Zero-length/degenerate span: credit in full when
                    // the session ends inside the window.
                    return if s.end_ts >= cutoff {
                        secs.round() as u64
                    } else {
                        0
                    };
                }
                let span = (s.end_ts - s.start_ts) as f64;
                let overlap = (s.end_ts - cutoff.max(s.start_ts)).max(0) as f64;
                (secs * (overlap / span)).round() as u64
            };
            global.today_secs += share_since(day_cutoff);
            global.week_secs += share_since(week_cutoff);
            global.month_secs += share_since(month_cutoff);
            let secs_u = secs.round() as u64;
            match s.format.as_str() {
                "PDF" => global.pdf_secs += secs_u,
                "EPUB" => global.epub_secs += secs_u,
                "CBZ" => global.cbz_secs += secs_u,
                _ => {}
            }
        }
        if let Some(active) = &self.active {
            let cur_secs = active.session_active_secs.round().max(0.0) as u64;
            // Prorate the live session like finished ones (by span
            // overlap) instead of crediting it to every window.
            let share = |cutoff: i64| -> u64 {
                if now_unix <= active.session_start_ts {
                    if now_unix >= cutoff { cur_secs } else { 0 }
                } else {
                    let span = (now_unix - active.session_start_ts) as f64;
                    let overlap = (now_unix - cutoff.max(active.session_start_ts)).max(0) as f64;
                    (cur_secs as f64 * (overlap / span)).round() as u64
                }
            };
            global.today_secs += share(day_cutoff);
            global.week_secs += share(week_cutoff);
            global.month_secs += share(month_cutoff);
            match active.format {
                DocFormat::Pdf => global.pdf_secs += cur_secs,
                DocFormat::Epub => global.epub_secs += cur_secs,
                DocFormat::Cbz => global.cbz_secs += cur_secs,
            }
        }

        let active_book = active_buf.map(|buf| {
            let total_pages = buf.page_count().max(1);
            let covered_pages = self
                .true_coverage_pages(&buf.path, buf.format)
                .min(total_pages);
            let coverage_pct = (covered_pages as f32 / total_pages as f32) * 100.0;
            let samples = self
                .pace_samples
                .get(&buf.path)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let pace_secs = trimmed_median_pace(samples);
            let cur = active_page as usize;

            let chapter_eta = pace_secs.and_then(|pace| {
                buf.toc
                    .iter()
                    .map(|t| t.page_idx as usize)
                    .find(|&p| p > cur)
                    .map(|next_p| {
                        let secs = ((next_p.saturating_sub(cur)) as f32 * pace)
                            .round()
                            .max(1.0) as u64;
                        format!("~{} ch", format_duration_compact(secs))
                    })
            });
            let book_eta = pace_secs.map(|pace| {
                let unread = total_pages.saturating_sub(covered_pages.max(cur + 1));
                let secs = (unread as f32 * pace).round().max(0.0) as u64;
                format!("~{} book", format_duration_compact(secs))
            });

            let mut focused_secs: u64 = self
                .sessions
                .iter()
                .filter(|s| s.file_path == buf.path)
                .map(|s| s.active_secs.max(0) as u64)
                .sum();
            let mut session_count = self
                .sessions
                .iter()
                .filter(|s| s.file_path == buf.path)
                .count();
            if let Some(a) = &self.active
                && a.file_path == buf.path
                && a.session_active_secs > 0.0
            {
                focused_secs += a.session_active_secs.round() as u64;
                session_count += 1;
            }

            let mut high_dwell_pages = Vec::new();
            let doc_dwells = self.page_dwell.get(&buf.path);
            let baseline = pace_secs.unwrap_or_else(|| {
                let mut page_times: Vec<f32> = doc_dwells
                    .map(|pages| pages.values().map(|rec| rec.total_secs).collect())
                    .unwrap_or_default();
                if page_times.is_empty() {
                    0.0
                } else {
                    page_times.sort_by(f32::total_cmp);
                    page_times[page_times.len() / 2]
                }
            });
            if baseline > 0.0
                && let Some(pages) = doc_dwells
            {
                let mut candidates: Vec<(&PageDwellRecord, f32)> = pages
                    .values()
                    .filter(|rec| rec.total_secs > baseline * 2.0)
                    .map(|rec| (rec, rec.total_secs / baseline))
                    .collect();
                candidates.sort_by(|a, b| b.0.total_secs.total_cmp(&a.0.total_secs));
                for (rec, mult) in candidates.into_iter().take(5) {
                    let chapter = chapter_for_page(&buf.toc, rec.page).map(|t| t.title.clone());
                    let logical_label = buf.page_label(rec.page as usize).map(str::to_owned);
                    high_dwell_pages.push(HighDwellPage {
                        page_idx: rec.page,
                        physical_1based: rec.page + 1,
                        logical_label,
                        chapter,
                        total_secs: rec.total_secs,
                        multiplier: mult,
                    });
                }
            }

            ActiveBookStats {
                title: buf.title.clone(),
                covered_pages,
                total_pages,
                coverage_pct,
                pace_secs,
                sample_count: samples.len(),
                chapter_eta,
                book_eta,
                focused_secs,
                session_count,
                high_dwell_pages,
            }
        });

        AnalyticsSnapshot {
            active_book,
            global,
        }
    }
}
