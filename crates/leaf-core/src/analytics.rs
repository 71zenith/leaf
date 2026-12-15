use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use smallvec::SmallVec;

use crate::buffer::{Buffer, DocFormat};
use crate::pane::PaneId;
use crate::store::{PageDwellRecord, StoreHandle};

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
    pub session_seen_pages: HashSet<u32>,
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
}

impl AnalyticsEngine {
    pub fn hydrate(
        &mut self,
        dwells: Vec<PageDwellRecord>,
        pace_by_path: impl IntoIterator<Item = (PathBuf, Vec<f32>)>,
    ) {
        self.page_dwell.clear();
        for d in dwells {
            self.page_dwell
                .entry(d.file_path.clone())
                .or_default()
                .insert(d.page, d);
        }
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
        } else {
            // Idle gap exceeded: credit only tail_grace, commit the
            // pre-idle dwell, and start a fresh segment.
            active.accumulated_secs += policy.tail_grace;
            self.commit_active_page_dwell(now_unix, store, false);
            if let Some(a) = &mut self.active {
                a.accumulated_secs = 0.0;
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
            } else {
                prev.accumulated_secs += policy.tail_grace;
            }
            prev.last_input_at = now;
        }

        // Preserve the seen-pages set when continuing inside the same
        // book (visit counting), unless the gap exceeded idle_cap.
        let mut carried_seen: Option<HashSet<u32>> = None;
        if let Some(prev) = &self.active {
            let policy = FormatDwellPolicy::for_format(prev.format);
            // No pace sample when the gap exceeded idle_cap: accumulated
            // time then includes tail_grace instead of the real gap, which
            // would inflate the sample with idle time.
            let record_pace = prev.is_sequential && same_book && prev_gap <= policy.idle_cap;
            self.commit_active_page_dwell(now_unix, store, record_pace);
            if same_book
                && !ignored
                && prev_gap <= policy.idle_cap
                && let Some(a) = &mut self.active
            {
                carried_seen = Some(std::mem::take(&mut a.session_seen_pages));
            }
        }

        if ignored || pages.is_empty() {
            self.active = None;
            return;
        }

        self.active = Some(ActiveDwell {
            pane_id,
            file_path,
            format,
            pages,
            last_input_at: now,
            accumulated_secs: 0.0,
            focused: window_focused,
            is_sequential,
            session_seen_pages: carried_seen.unwrap_or_default(),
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
            prev.last_input_at = now;
        }
        self.commit_active_page_dwell(now_unix, store, false);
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
            entry.total_secs += share;
            entry.visits += visit_delta;
            entry.last_ts = now_unix;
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
}
