use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use smallvec::SmallVec;

use crate::buffer::{Buffer, DocFormat};
use crate::pane::PaneId;
use crate::store::{PageDwellRecord, StoreHandle};

const PACE_RING_CAP: usize = 30;
const PACE_CONFIDENCE_MIN_SAMPLES: usize = 5;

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

/// The pane, document and visible pages a page-change event describes.
#[derive(Debug, Clone)]
pub struct PageChange {
    pub pane_id: PaneId,
    pub file_path: PathBuf,
    pub format: DocFormat,
    pub pages: SmallVec<[usize; 2]>,
    pub is_sequential: bool,
    pub window_focused: bool,
    pub ignored: bool,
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
fn trimmed_median_pace(samples: &[f32]) -> Option<f32> {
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

pub(crate) fn format_duration_compact(total_secs: u64) -> String {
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
        tracing::info!(
            dwell_docs = self.page_dwell.len(),
            pace_docs = self.pace_samples.len(),
            "analytics hydrated"
        );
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
            // Idle gap exceeded: credit only tail_grace and start a fresh segment.
            tracing::debug!(
                path = %active.file_path.display(),
                dt,
                idle_cap = policy.idle_cap,
                tail_grace = policy.tail_grace,
                "analytics idle gap exceeded; splitting dwell segment"
            );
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
                // No pace sample on focus loss: window switching cuts the segment,
                // fragmenting one page's dwell into many short ones.
                self.commit_active_page_dwell(now_unix, store, false);
            }
        } else {
            active.focused = true;
            active.last_input_at = now;
        }
    }

    pub fn on_page_or_buffer_change_at(
        &mut self,
        change: PageChange,
        now: Instant,
        now_unix: i64,
        store: Option<&StoreHandle>,
    ) {
        let PageChange {
            pane_id,
            file_path,
            format,
            pages,
            is_sequential,
            window_focused,
            ignored,
        } = change;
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

        // Finalize the outgoing dwell first, keeping the session open for the same book.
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

        // Carry seen pages within the same book, unless the gap exceeded idle_cap.
        let mut carried_seen: Option<HashSet<u32>> = None;
        if let Some(prev) = &self.active {
            let policy = FormatDwellPolicy::for_format(prev.format);
            // Skip the pace sample past idle_cap: tail_grace replaces the real gap
            // and would inflate the sample with idle time.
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
        tracing::debug!(
            had_active = self.active.is_some(),
            "analytics flushing on shutdown"
        );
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

        // Record partial shares even below min_dwell: coverage gates on cumulative total_secs.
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
            if let Some(store_handle) = store {
                store_handle.record_page_dwell(path.clone(), p, share, visit_delta, now_unix);
            }
        }

        if pace_eligible {
            let ring = self.pace_samples.entry(path.clone()).or_default();
            ring.push(share);
            if ring.len() > PACE_RING_CAP {
                let excess = ring.len() - PACE_RING_CAP;
                ring.drain(0..excess);
            }
            if let Some(store_handle) = store {
                let json = serde_json::to_string(ring).unwrap_or_else(|e| {
                    tracing::warn!(
                        %e,
                        path = %path.display(),
                        "analytics pace_samples serialize failed; persisting empty array"
                    );
                    "[]".to_owned()
                });
                store_handle.update_pace_samples(path, json);
            }
        }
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

    fn pace_for_book(&self, path: &Path) -> Option<f32> {
        self.pace_samples
            .get(path)
            .and_then(|s| trimmed_median_pace(s))
    }

    pub fn statusline_eta(&self, buffer: &Buffer, active_page: u32) -> Option<String> {
        let pace = self.pace_for_book(&buffer.path)?;
        let total = buffer.page_count();
        if total == 0 {
            return None;
        }
        let cur = active_page as usize;
        if let Some(next_ch_page) = buffer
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
