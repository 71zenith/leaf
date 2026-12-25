use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod calibre;
mod cover;
mod index;

pub use calibre::query_calibre_library;
pub use cover::{CachedCover, CoverCache, load_or_generate_cover};
pub use index::{LibrarySection, build_library_items_and_sections};

use crate::buffer::DocFormat;
use crate::config::{CalibreConfig, LibraryViewMode};

const LIBRARY_PADDING_H: f32 = 24.0;
pub const LIBRARY_CARD_GAP: f32 = 12.0;
pub const LIBRARY_SECTION_HEADER_H: f32 = 30.0;
pub const LIBRARY_CARD_META_H: f32 = 58.0;
pub const LIBRARY_LIST_ROW_H: f32 = 50.0;

/// Number of grid columns that fit inside `avail_w` given `cell_w` and `gap`.
#[inline]
pub fn grid_cols(avail_w: f32, cell_w: f32, gap: f32) -> usize {
    ((avail_w.max(cell_w) + gap) / (cell_w + gap))
        .floor()
        .max(1.0) as usize
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    NamedSeries,
    Standalone,
    LeafLibrary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryFormat {
    pub format: DocFormat,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CalibreBookRecord {
    pub id: i64,
    pub title: String,
    pub authors: Vec<String>,
    pub series_name: Option<String>,
    pub series_index: Option<f64>,
    pub cover_path: Option<PathBuf>,
    pub formats: Vec<LibraryFormat>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LibraryItemKind {
    Calibre {
        id: i64,
        title: String,
        authors: Vec<String>,
        series_name: Option<String>,
        series_index: Option<f64>,
        cover_path: Option<PathBuf>,
        formats: Vec<LibraryFormat>,
    },
    Local {
        path: PathBuf,
        title: String,
        format: DocFormat,
        missing_on_disk: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryItem {
    pub key: String,
    pub kind: LibraryItemKind,
    pub progress: f32,
    pub last_opened: i64,
    pub search_haystack: String,
}

impl LibraryItem {
    fn compute_search_haystack(kind: &LibraryItemKind) -> String {
        match kind {
            LibraryItemKind::Calibre {
                title,
                authors,
                series_name,
                formats,
                ..
            } => {
                let series = series_name.as_deref().unwrap_or("");
                let auth = authors.join(" ");
                let fmts: Vec<&str> = formats.iter().map(|f| f.format.as_str()).collect();
                format!("{series} {title} {auth} {}", fmts.join(" "))
            }
            LibraryItemKind::Local { title, format, .. } => {
                format!("{title} {}", format.as_str())
            }
        }
    }

    pub fn new(key: String, kind: LibraryItemKind, progress: f32, last_opened: i64) -> Self {
        let search_haystack = Self::compute_search_haystack(&kind);
        Self {
            key,
            kind,
            progress,
            last_opened,
            search_haystack,
        }
    }

    pub fn title(&self) -> &str {
        match &self.kind {
            LibraryItemKind::Calibre { title, .. } => title,
            LibraryItemKind::Local { title, .. } => title,
        }
    }

    pub fn authors_display(&self) -> String {
        match &self.kind {
            LibraryItemKind::Calibre { authors, .. } => {
                if authors.is_empty() {
                    String::new()
                } else {
                    authors.join(", ")
                }
            }
            LibraryItemKind::Local { format, .. } => format.as_str().to_owned(),
        }
    }

    pub fn series_index(&self) -> Option<f64> {
        match &self.kind {
            LibraryItemKind::Calibre { series_index, .. } => *series_index,
            LibraryItemKind::Local { .. } => None,
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self.kind, LibraryItemKind::Local { .. })
    }

    pub fn is_missing(&self) -> bool {
        matches!(
            self.kind,
            LibraryItemKind::Local {
                missing_on_disk: true,
                ..
            }
        )
    }

    pub fn local_path(&self) -> Option<&Path> {
        match &self.kind {
            LibraryItemKind::Local { path, .. } => Some(path.as_path()),
            LibraryItemKind::Calibre { .. } => None,
        }
    }

    pub fn cover_path(&self) -> Option<&Path> {
        match &self.kind {
            LibraryItemKind::Calibre { cover_path, .. } => cover_path.as_deref(),
            LibraryItemKind::Local { .. } => None,
        }
    }

    fn preferred_format(&self, priority: &[String]) -> Option<&LibraryFormat> {
        match &self.kind {
            LibraryItemKind::Calibre { formats, .. } => {
                for want in priority {
                    let wanted = want.trim().to_ascii_uppercase();
                    if let Some(found) = formats
                        .iter()
                        .find(|format| format.format.as_str() == wanted)
                    {
                        return Some(found);
                    }
                }
                formats.first()
            }
            LibraryItemKind::Local { .. } => None,
        }
    }

    pub fn open_target(&self, priority: &[String]) -> Option<(DocFormat, PathBuf)> {
        match &self.kind {
            LibraryItemKind::Calibre { .. } => self
                .preferred_format(priority)
                .map(|format| (format.format, format.path.clone())),
            LibraryItemKind::Local {
                path,
                format,
                missing_on_disk,
                ..
            } => (!missing_on_disk).then(|| (*format, path.clone())),
        }
    }

    pub fn primary_format_str(&self, priority: &[String]) -> &'static str {
        match &self.kind {
            LibraryItemKind::Calibre { .. } => self
                .preferred_format(priority)
                .map(|f| f.format.as_str())
                .unwrap_or("DOC"),
            LibraryItemKind::Local { format, .. } => format.as_str(),
        }
    }

    fn format_vol_number(idx: f64) -> String {
        if (idx - idx.round()).abs() < 0.001 {
            format!("Vol. {}", idx.round() as i64)
        } else {
            format!("Vol. {idx:.1}")
        }
    }

    pub fn grid_subtitle(&self, section: SectionKind, priority: &[String]) -> String {
        match (&self.kind, section) {
            (
                LibraryItemKind::Calibre {
                    series_index,
                    authors,
                    ..
                },
                SectionKind::NamedSeries,
            ) => {
                if let Some(idx) = series_index {
                    Self::format_vol_number(*idx)
                } else if !authors.is_empty() {
                    authors.join(", ")
                } else {
                    self.primary_format_str(priority).to_owned()
                }
            }
            (LibraryItemKind::Calibre { authors, .. }, _) => {
                if !authors.is_empty() {
                    authors.join(", ")
                } else {
                    self.primary_format_str(priority).to_owned()
                }
            }
            (
                LibraryItemKind::Local {
                    format,
                    missing_on_disk,
                    ..
                },
                _,
            ) => {
                if *missing_on_disk {
                    format!("{} · [MISSING]", format.as_str())
                } else {
                    let pct = (self.progress * 100.0).round() as u32;
                    format!("{} · {pct}%", format.as_str())
                }
            }
        }
    }

    pub fn list_volume_column(&self, section: SectionKind) -> String {
        match (&self.kind, section) {
            (
                LibraryItemKind::Calibre {
                    series_index: Some(idx),
                    ..
                },
                SectionKind::NamedSeries,
            ) => Self::format_vol_number(*idx),
            (LibraryItemKind::Calibre { .. }, _) => String::new(),
            (LibraryItemKind::Local { .. }, _) => "LOCAL".to_owned(),
        }
    }

    pub fn list_format_progress(&self, priority: &[String]) -> String {
        if self.is_missing() {
            return "[MISSING]".to_owned();
        }
        let fmt = self.primary_format_str(priority);
        let pct = (self.progress * 100.0).round() as u32;
        format!("{fmt} · {pct}%")
    }
}

#[derive(Debug, Clone)]
struct CursorCoords {
    section_idx: usize,
    row_in_section: usize,
    col_in_section: usize,
    item_idx: usize,
}

#[derive(Debug, Clone)]
struct RowLayout {
    row_in_section: usize,
    items: Vec<usize>,
    y_start: f32,
    height: f32,
}

#[derive(Debug, Clone)]
struct CachedFlatRows {
    rev: u64,
    cols: usize,
    view_mode: LibraryViewMode,
    card_w_bits: u32,
    rows: Arc<Vec<RowLayout>>,
}

#[derive(Debug, Clone)]
pub struct LibraryState {
    pub all_items: Vec<LibraryItem>,
    pub all_sections: Vec<LibrarySection>,
    pub visible_sections: Vec<LibrarySection>,
    pub view_mode: LibraryViewMode,
    pub card_width: f32,
    pub selected_key: Option<String>,
    pub preferred_column: usize,
    pub scroll_y: f32,
    pub filter_query: String,
    pub loading: bool,
    pub(crate) key_to_idx: HashMap<String, usize>,
    visible_pos_by_idx: Vec<Option<(usize, usize)>>,
    layout_rev: u64,
    flat_rows_cache: RefCell<Option<CachedFlatRows>>,
}

impl LibraryState {
    pub fn from_config(cfg: &CalibreConfig) -> Self {
        Self {
            all_items: Vec::new(),
            all_sections: Vec::new(),
            visible_sections: Vec::new(),
            view_mode: cfg.default_mode,
            card_width: cfg.card_width,
            selected_key: None,
            preferred_column: 0,
            scroll_y: 0.0,
            filter_query: String::new(),
            loading: true,
            key_to_idx: HashMap::new(),
            visible_pos_by_idx: Vec::new(),
            layout_rev: 0,
            flat_rows_cache: RefCell::new(None),
        }
    }

    fn rebuild_key_index(&mut self) {
        self.key_to_idx.clear();
        self.key_to_idx.reserve(self.all_items.len());
        for (idx, item) in self.all_items.iter().enumerate() {
            self.key_to_idx.insert(item.key.clone(), idx);
        }
    }

    fn rebuild_visible_positions(&mut self) {
        self.visible_pos_by_idx.clear();
        self.visible_pos_by_idx.resize(self.all_items.len(), None);
        for (sec_idx, section) in self.visible_sections.iter().enumerate() {
            for (pos, &item_idx) in section.items.iter().enumerate() {
                if let Some(slot) = self.visible_pos_by_idx.get_mut(item_idx) {
                    *slot = Some((sec_idx, pos));
                }
            }
        }
    }

    pub fn set_data(&mut self, items: Vec<LibraryItem>, sections: Vec<LibrarySection>) {
        let item_count = items.len();
        let section_count = sections.len();
        self.all_items = items;
        self.all_sections = sections;
        self.loading = false;
        self.rebuild_key_index();
        tracing::debug!(
            items = item_count,
            sections = section_count,
            "library data updated"
        );
        self.apply_filter();
    }

    pub fn cols_for_width(&self, pane_w: f32) -> usize {
        match self.view_mode {
            LibraryViewMode::Grid => grid_cols(
                pane_w - LIBRARY_PADDING_H,
                self.card_width,
                LIBRARY_CARD_GAP,
            ),
            LibraryViewMode::List => 1,
        }
    }

    pub fn card_cover_height(&self) -> f32 {
        (self.card_width * 226.0 / 160.0).round()
    }

    pub fn grid_card_height(&self) -> f32 {
        self.card_cover_height() + LIBRARY_CARD_META_H
    }

    pub fn total_visible_items(&self) -> usize {
        self.visible_sections.iter().map(|s| s.items.len()).sum()
    }

    pub fn status_filter_badge(&self) -> Option<String> {
        if self.filter_query.is_empty() {
            None
        } else {
            Some(format!("FILTER: \"{}\"", self.filter_query))
        }
    }

    pub fn apply_filter(&mut self) {
        let q = self.filter_query.trim();
        if q.is_empty() {
            self.visible_sections = self.all_sections.clone();
        } else {
            let filter = ParsedLibraryFilter::parse(q);
            let terms: Vec<String> = filter
                .free_text
                .split_whitespace()
                .map(str::to_lowercase)
                .collect();
            let mut matched_set: HashSet<usize> = HashSet::new();
            for (idx, item) in self.all_items.iter().enumerate() {
                if !filter.matches_structured(item) {
                    continue;
                }
                if !terms.is_empty() {
                    let hay = item.search_haystack.to_lowercase();
                    if !terms.iter().all(|t| hay.contains(t.as_str())) {
                        continue;
                    }
                }
                matched_set.insert(idx);
            }
            self.visible_sections = self
                .all_sections
                .iter()
                .filter_map(|section| {
                    let filtered: Vec<usize> = section
                        .items
                        .iter()
                        .copied()
                        .filter(|idx| matched_set.contains(idx))
                        .collect();
                    if filtered.is_empty() {
                        None
                    } else {
                        Some(LibrarySection {
                            name: section.name.clone(),
                            kind: section.kind,
                            items: filtered,
                        })
                    }
                })
                .collect();
        }

        self.rebuild_visible_positions();
        self.layout_rev = self.layout_rev.wrapping_add(1);
        *self.flat_rows_cache.borrow_mut() = None;

        tracing::debug!(
            has_query = !self.filter_query.trim().is_empty(),
            query_len = self.filter_query.trim().len(),
            total_items = self.all_items.len(),
            visible_sections = self.visible_sections.len(),
            visible_items = self.total_visible_items(),
            layout_rev = self.layout_rev,
            "library filter applied"
        );

        if self.visible_sections.is_empty() {
            self.scroll_y = 0.0;
        }
        if let Some(selected_key) = &self.selected_key
            && let Some(&idx) = self.key_to_idx.get(selected_key)
            && self.visible_pos_by_idx.get(idx).and_then(|o| *o).is_some()
        {
            return;
        }
        self.selected_key = self
            .visible_sections
            .first()
            .and_then(|s| s.items.first())
            .map(|&i| self.all_items[i].key.clone());
        self.preferred_column = 0;
        if self.selected_key.is_none() {
            self.scroll_y = 0.0;
        }
    }

    pub fn clear_filter(&mut self) {
        self.filter_query.clear();
        self.apply_filter();
    }

    pub fn selected_item(&self) -> Option<&LibraryItem> {
        let key = self.selected_key.as_deref()?;
        let &idx = self.key_to_idx.get(key)?;
        self.visible_pos_by_idx.get(idx).and_then(|o| *o)?;
        self.all_items.get(idx)
    }

    pub fn item_by_key(&self, key: &str) -> Option<&LibraryItem> {
        let &idx = self.key_to_idx.get(key)?;
        self.all_items.get(idx)
    }

    fn flat_rows(&self, cols: usize) -> Arc<Vec<RowLayout>> {
        let cols = cols.max(1);
        let card_w_bits = self.card_width.to_bits();
        if let Some(cached) = self.flat_rows_cache.borrow().as_ref()
            && cached.rev == self.layout_rev
            && cached.cols == cols
            && cached.view_mode == self.view_mode
            && cached.card_w_bits == card_w_bits
        {
            tracing::trace!(
                rev = self.layout_rev,
                cols,
                rows = cached.rows.len(),
                "library flat rows cache hit"
            );
            return Arc::clone(&cached.rows);
        }

        let mut out = Vec::new();
        let mut y = 8.0_f32;
        let row_h = match self.view_mode {
            LibraryViewMode::Grid => self.grid_card_height() + LIBRARY_CARD_GAP,
            LibraryViewMode::List => LIBRARY_LIST_ROW_H,
        };

        for section in &self.visible_sections {
            if section.items.is_empty() {
                continue;
            }
            y += LIBRARY_SECTION_HEADER_H;
            if self.view_mode == LibraryViewMode::Grid {
                y += 8.0;
            }
            for (r_idx, chunk) in section.items.chunks(cols).enumerate() {
                out.push(RowLayout {
                    row_in_section: r_idx,
                    items: chunk.to_vec(),
                    y_start: y,
                    height: row_h,
                });
                y += row_h;
            }
            y += 10.0;
        }
        let row_count = out.len();
        let rows = Arc::new(out);
        *self.flat_rows_cache.borrow_mut() = Some(CachedFlatRows {
            rev: self.layout_rev,
            cols,
            view_mode: self.view_mode,
            card_w_bits,
            rows: Arc::clone(&rows),
        });
        tracing::trace!(
            rev = self.layout_rev,
            cols,
            view_mode = ?self.view_mode,
            rows = row_count,
            "library flat rows cache recomputed"
        );
        rows
    }

    pub fn total_content_height(&self, pane_w: f32) -> f32 {
        let cols = self.cols_for_width(pane_w);
        let rows = self.flat_rows(cols);
        rows.last()
            .map(|r| r.y_start + r.height + 16.0)
            .unwrap_or(100.0)
    }

    fn selected_coords(&self, cols: usize) -> Option<CursorCoords> {
        let selected_key = self.selected_key.as_deref()?;
        let &item_idx = self.key_to_idx.get(selected_key)?;
        let (sec_idx, pos) = self.visible_pos_by_idx.get(item_idx).and_then(|o| *o)?;
        let cols = cols.max(1);
        Some(CursorCoords {
            section_idx: sec_idx,
            row_in_section: pos / cols,
            col_in_section: pos % cols,
            item_idx,
        })
    }

    fn select_item_index(&mut self, item_idx: usize) {
        if let Some(item) = self.all_items.get(item_idx) {
            self.selected_key = Some(item.key.clone());
        }
    }

    pub fn select_by_key(&mut self, key: &str, pane_w: f32, pane_h: f32) -> bool {
        let cols = self.cols_for_width(pane_w);
        if let Some(&item_idx) = self.key_to_idx.get(key)
            && let Some((_, pos)) = self.visible_pos_by_idx.get(item_idx).and_then(|o| *o)
        {
            self.selected_key = Some(key.to_owned());
            self.preferred_column = pos % cols.max(1);
            self.ensure_cursor_visible(pane_w, pane_h);
            return true;
        }
        false
    }

    /// Clamp scroll into range without moving toward cursor (restore at new pane size).
    pub fn clamp_scroll(&mut self, pane_w: f32, pane_h: f32) {
        let eff_h = pane_h.max(40.0);
        let max_scroll = (self.total_content_height(pane_w) - eff_h).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
    }

    pub fn ensure_cursor_visible(&mut self, pane_w: f32, pane_h: f32) {
        let eff_h = pane_h.max(40.0);
        let cols = self.cols_for_width(pane_w);
        let rows = self.flat_rows(cols);
        let total_h = self.total_content_height(pane_w);
        let max_scroll = (total_h - eff_h).max(0.0);
        if let Some(sel_idx) = self.selected_coords(cols).map(|c| c.item_idx)
            && let Some(row) = rows.iter().find(|r| r.items.contains(&sel_idx))
        {
            let top_pad = if row.row_in_section == 0 {
                LIBRARY_SECTION_HEADER_H + 8.0
            } else {
                8.0
            };
            let item_top = (row.y_start - top_pad).max(0.0);
            let item_bot = row.y_start + row.height + 16.0;
            if item_top < self.scroll_y {
                self.scroll_y = item_top;
            } else if item_bot > self.scroll_y + eff_h {
                self.scroll_y = (item_bot - eff_h).max(0.0);
            }
        }
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
    }

    /// `h`: in Grid moves left 1 column; in List jumps to first item of current section.
    pub fn move_left(&mut self, pane_w: f32, pane_h: f32) {
        let cols = self.cols_for_width(pane_w);
        let Some(c) = self.selected_coords(cols) else {
            return;
        };
        if self.view_mode == LibraryViewMode::List {
            if let Some(first_idx) = self.visible_sections[c.section_idx].items.first().copied() {
                self.select_item_index(first_idx);
                self.preferred_column = 0;
                self.ensure_cursor_visible(pane_w, pane_h);
            }
            return;
        }
        if c.col_in_section > 0 {
            let section = &self.visible_sections[c.section_idx];
            let target_pos = c.row_in_section * cols + (c.col_in_section - 1);
            if let Some(&idx) = section.items.get(target_pos) {
                self.select_item_index(idx);
                self.preferred_column = c.col_in_section - 1;
                self.ensure_cursor_visible(pane_w, pane_h);
            }
        }
    }

    /// `l`: in Grid moves right 1 column; in List returns `true` so caller opens selected book.
    pub fn move_right(&mut self, pane_w: f32, pane_h: f32) -> bool {
        if self.view_mode == LibraryViewMode::List {
            return self.selected_item().is_some();
        }
        let cols = self.cols_for_width(pane_w);
        let Some(c) = self.selected_coords(cols) else {
            return false;
        };
        let section = &self.visible_sections[c.section_idx];
        let next_column = c.col_in_section + 1;
        if next_column < cols {
            let target_pos = c.row_in_section * cols + next_column;
            if let Some(&idx) = section.items.get(target_pos) {
                self.select_item_index(idx);
                self.preferred_column = next_column;
                self.ensure_cursor_visible(pane_w, pane_h);
            }
        }
        false
    }

    /// `j`: down one row, preserving `preferred_column` across ragged series boundaries.
    pub fn move_down(&mut self, count: usize, pane_w: f32, pane_h: f32) {
        let cols = self.cols_for_width(pane_w);
        let rows = self.flat_rows(cols);
        if rows.is_empty() {
            return;
        }
        let Some(c) = self.selected_coords(cols) else {
            if let Some(&first) = rows[0].items.first() {
                self.select_item_index(first);
                self.ensure_cursor_visible(pane_w, pane_h);
            }
            return;
        };
        let Some(cur_flat_row) = rows.iter().position(|r| r.items.contains(&c.item_idx)) else {
            return;
        };
        let target_flat_row = (cur_flat_row + count.max(1)).min(rows.len() - 1);
        let target_row = &rows[target_flat_row];
        if target_row.items.is_empty() {
            return;
        }
        let target_column = self.preferred_column.min(target_row.items.len() - 1);
        self.select_item_index(target_row.items[target_column]);
        self.ensure_cursor_visible(pane_w, pane_h);
    }

    /// `k`: up one row, preserving `preferred_column` across ragged series boundaries.
    pub fn move_up(&mut self, count: usize, pane_w: f32, pane_h: f32) {
        let cols = self.cols_for_width(pane_w);
        let rows = self.flat_rows(cols);
        if rows.is_empty() {
            return;
        }
        let Some(c) = self.selected_coords(cols) else {
            if let Some(&first) = rows[0].items.first() {
                self.select_item_index(first);
                self.ensure_cursor_visible(pane_w, pane_h);
            }
            return;
        };
        let Some(cur_flat_row) = rows.iter().position(|r| r.items.contains(&c.item_idx)) else {
            return;
        };
        let target_flat_row = cur_flat_row.saturating_sub(count.max(1));
        let target_row = &rows[target_flat_row];
        if target_row.items.is_empty() {
            return;
        }
        let target_column = self.preferred_column.min(target_row.items.len() - 1);
        self.select_item_index(target_row.items[target_column]);
        self.ensure_cursor_visible(pane_w, pane_h);
    }

    pub fn prev_section(&mut self, count: usize, pane_w: f32, pane_h: f32) {
        if self.visible_sections.is_empty() {
            return;
        }
        let cols = self.cols_for_width(pane_w);
        let cur_sec = self
            .selected_coords(cols)
            .map(|c| c.section_idx)
            .unwrap_or(0);
        let cur_first = self.visible_sections[cur_sec].items.first().copied();
        let target_sec = if count <= 1
            && self
                .selected_coords(cols)
                .is_some_and(|c| Some(c.item_idx) != cur_first)
        {
            cur_sec
        } else {
            cur_sec.saturating_sub(count.max(1))
        };
        if let Some(&idx) = self.visible_sections[target_sec].items.first() {
            self.select_item_index(idx);
            self.preferred_column = 0;
            self.ensure_cursor_visible(pane_w, pane_h);
        }
    }

    pub fn next_section(&mut self, count: usize, pane_w: f32, pane_h: f32) {
        if self.visible_sections.is_empty() {
            return;
        }
        let cols = self.cols_for_width(pane_w);
        let cur_sec = self
            .selected_coords(cols)
            .map(|c| c.section_idx)
            .unwrap_or(0);
        let target_sec = (cur_sec + count.max(1)).min(self.visible_sections.len() - 1);
        if let Some(&idx) = self.visible_sections[target_sec].items.first() {
            self.select_item_index(idx);
            self.preferred_column = 0;
            self.ensure_cursor_visible(pane_w, pane_h);
        }
    }

    pub fn goto_first(&mut self, count: Option<u32>, pane_w: f32, pane_h: f32) {
        let cols = self.cols_for_width(pane_w);
        if let Some(n) = count {
            let target_flat = n.saturating_sub(1) as usize;
            let flat: Vec<usize> = self
                .visible_sections
                .iter()
                .flat_map(|s| s.items.iter().copied())
                .collect();
            if let Some(&idx) = flat.get(target_flat).or_else(|| flat.last()) {
                self.select_item_index(idx);
                if let Some(c) = self.selected_coords(cols) {
                    self.preferred_column = c.col_in_section;
                }
                self.ensure_cursor_visible(pane_w, pane_h);
            }
            return;
        }
        if let Some(&first) = self.visible_sections.first().and_then(|s| s.items.first()) {
            self.select_item_index(first);
            self.preferred_column = 0;
            self.ensure_cursor_visible(pane_w, pane_h);
        }
    }

    pub fn goto_last(&mut self, count: Option<u32>, pane_w: f32, pane_h: f32) {
        if count.is_some() {
            self.goto_first(count, pane_w, pane_h);
            return;
        }
        let cols = self.cols_for_width(pane_w);
        if let Some(&last) = self.visible_sections.last().and_then(|s| s.items.last()) {
            self.select_item_index(last);
            if let Some(c) = self.selected_coords(cols) {
                self.preferred_column = c.col_in_section;
            }
            self.ensure_cursor_visible(pane_w, pane_h);
        }
    }

    /// Keys of items currently visible in the viewport, in render order.
    pub fn visible_item_keys(&self, pane_w: f32, pane_h: f32) -> Vec<String> {
        let cols = self.cols_for_width(pane_w);
        let vis_top = self.scroll_y;
        let vis_bot = self.scroll_y + pane_h.max(1.0);
        let mut y_cursor = 6.0f32; // SPACING_SM
        let mut out = Vec::new();
        for section in &self.visible_sections {
            if section.items.is_empty() {
                continue;
            }
            y_cursor += LIBRARY_SECTION_HEADER_H;
            if self.view_mode == LibraryViewMode::Grid {
                y_cursor += 6.0;
            }
            let row_h = match self.view_mode {
                LibraryViewMode::Grid => self.grid_card_height() + LIBRARY_CARD_GAP,
                LibraryViewMode::List => LIBRARY_LIST_ROW_H,
            };
            for chunk in section.items.chunks(cols) {
                let row_top = y_cursor;
                let row_bot = y_cursor + row_h;
                y_cursor = row_bot;
                if row_bot <= vis_top || row_top >= vis_bot {
                    continue;
                }
                for &idx in chunk {
                    out.push(self.all_items[idx].key.clone());
                }
            }
            y_cursor += 10.0; // SPACING_MD
        }
        out
    }

    pub fn scroll_by_wheel(&mut self, dy: f32, pane_w: f32, pane_h: f32) {
        let max_scroll = (self.total_content_height(pane_w) - pane_h).max(0.0);
        self.scroll_y = (self.scroll_y + dy).clamp(0.0, max_scroll);
    }

    pub fn half_page_down(&mut self, pane_w: f32, pane_h: f32) {
        self.scroll_band_step((pane_h * 0.5).max(80.0), true, pane_w, pane_h);
    }

    pub fn half_page_up(&mut self, pane_w: f32, pane_h: f32) {
        self.scroll_band_step((pane_h * 0.5).max(80.0), false, pane_w, pane_h);
    }

    fn scroll_band_step(&mut self, delta: f32, down: bool, pane_w: f32, pane_h: f32) {
        let cols = self.cols_for_width(pane_w);
        let rows = self.flat_rows(cols);
        if rows.is_empty() {
            return;
        }
        let total_h = self.total_content_height(pane_w);
        let max_scroll = (total_h - pane_h).max(0.0);
        self.scroll_y = if down {
            (self.scroll_y + delta).min(max_scroll)
        } else {
            (self.scroll_y - delta).max(0.0)
        };

        // Keep cursor inside the visible band.
        if let Some(c) = self.selected_coords(cols)
            && let Some(row) = rows.iter().find(|r| r.items.contains(&c.item_idx))
        {
            let in_band =
                row.y_start + row.height > self.scroll_y && row.y_start < self.scroll_y + pane_h;
            if in_band {
                return;
            }
        }
        let target_y = if down {
            self.scroll_y + 16.0
        } else {
            (self.scroll_y + pane_h - 40.0).max(self.scroll_y)
        };
        if let Some(row) = rows
            .iter()
            .find(|r| r.y_start + r.height >= target_y)
            .or_else(|| rows.last())
        {
            let col = self.preferred_column.min(row.items.len() - 1);
            self.select_item_index(row.items[col]);
        }
    }

    pub fn toggle_view_mode(&mut self, pane_w: f32, pane_h: f32) {
        self.view_mode = match self.view_mode {
            LibraryViewMode::Grid => LibraryViewMode::List,
            LibraryViewMode::List => LibraryViewMode::Grid,
        };
        tracing::debug!(view_mode = ?self.view_mode, "toggled library view mode");
        let cols = self.cols_for_width(pane_w);
        if let Some(c) = self.selected_coords(cols) {
            self.preferred_column = c.col_in_section;
        }
        self.ensure_cursor_visible(pane_w, pane_h);
    }

    /// Returns keys of visible items plus a 1-row prefetch buffer above & below.
    pub fn visible_item_keys_with_prefetch(&self, pane_w: f32, pane_h: f32) -> Vec<String> {
        let cols = self.cols_for_width(pane_w);
        let rows = self.flat_rows(cols);
        let band_pad = match self.view_mode {
            LibraryViewMode::Grid => self.grid_card_height() + LIBRARY_CARD_GAP,
            LibraryViewMode::List => LIBRARY_LIST_ROW_H,
        };
        let min_y = (self.scroll_y - band_pad).max(0.0);
        let max_y = self.scroll_y + pane_h + band_pad;
        let mut keys = Vec::new();
        for row in rows.iter() {
            if row.y_start + row.height >= min_y && row.y_start <= max_y {
                for &idx in &row.items {
                    if let Some(item) = self.all_items.get(idx) {
                        keys.push(item.key.clone());
                    }
                }
            }
        }
        keys
    }

    pub fn step_item(&mut self, forward: bool, pane_w: f32, pane_h: f32) {
        let flat: Vec<usize> = self
            .visible_sections
            .iter()
            .flat_map(|s| s.items.iter().copied())
            .collect();
        if flat.is_empty() {
            return;
        }
        let cols = self.cols_for_width(pane_w);
        let cur_idx = self.selected_coords(cols).map(|c| c.item_idx);
        let pos = cur_idx
            .and_then(|ci| flat.iter().position(|&idx| idx == ci))
            .unwrap_or(0);
        let next_pos = if forward {
            (pos + 1) % flat.len()
        } else {
            pos.checked_sub(1).unwrap_or(flat.len() - 1)
        };
        self.select_item_index(flat[next_pos]);
        if let Some(c) = self.selected_coords(cols) {
            self.preferred_column = c.col_in_section;
        }
        self.ensure_cursor_visible(pane_w, pane_h);
    }

    pub fn remove_local_item(&mut self, path: &Path) {
        let target_key = local_book_key(path);
        let Some(pos) = self.all_items.iter().position(|i| i.key == target_key) else {
            tracing::trace!(path = %path.display(), "remove_local_item: item not found");
            return;
        };
        // Neighbor in visible order: next item, else previous (never jump to first).
        let visible: Vec<usize> = self
            .visible_sections
            .iter()
            .flat_map(|s| s.items.iter().copied())
            .filter(|&i| i != pos)
            .collect();
        let next_key = self
            .visible_sections
            .iter()
            .flat_map(|s| s.items.iter().copied())
            .position(|i| i == pos)
            .and_then(|vpos| {
                // `visible` excludes pos: visible[vpos] is next, visible[vpos-1] previous.
                visible
                    .get(vpos)
                    .or_else(|| vpos.checked_sub(1).and_then(|p| visible.get(p)))
            })
            .map(|&i| self.all_items[i].key.clone());
        self.all_items.remove(pos);
        for section in &mut self.all_sections {
            section.items.retain(|&i| i != pos);
            for idx in &mut section.items {
                if *idx > pos {
                    *idx -= 1;
                }
            }
        }
        self.all_sections.retain(|s| !s.items.is_empty());
        self.rebuild_key_index();
        tracing::debug!(
            path = %path.display(),
            removed_index = pos,
            remaining_items = self.all_items.len(),
            "removed local library item"
        );
        if self.selected_key.as_deref() == Some(target_key.as_str()) {
            self.selected_key = next_key;
        }
        self.apply_filter();
    }
}

/// Library key for a local document: valid UTF-8 keeps `local:<path>`, while
/// invalid bytes are hex-encoded so distinct files cannot collide lossily.
pub fn local_book_key(path: &Path) -> String {
    // U+0001-prefixed paths also take hex form (reserved marker), so keys never collide.
    match path.to_str().filter(|s| !s.starts_with('\u{1}')) {
        Some(s) => format!("local:{s}"),
        None => {
            let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
            let mut hex = String::with_capacity(bytes.len() * 2 + 7);
            hex.push_str("local:\u{1}");
            for b in bytes {
                hex.push_str(&format!("{b:02x}"));
            }
            hex
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct ParsedLibraryFilter {
    authors: Vec<String>,
    series: Vec<String>,
    formats: Vec<String>,
    status: Option<LibraryReadStatus>,
    pub(crate) free_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibraryReadStatus {
    Unread,
    Reading,
    Finished,
}

impl ParsedLibraryFilter {
    pub(crate) fn parse(query: &str) -> Self {
        let mut out = Self::default();
        let mut rest = Vec::new();
        for tok in query.split_whitespace() {
            let lower = tok.to_ascii_lowercase();
            if let Some(v) = lower.strip_prefix("author:") {
                if !v.is_empty() {
                    out.authors.push(v.to_owned());
                }
            } else if let Some(v) = lower.strip_prefix("series:") {
                if !v.is_empty() {
                    out.series.push(v.to_owned());
                }
            } else if let Some(v) = lower
                .strip_prefix("fmt:")
                .or_else(|| lower.strip_prefix("format:"))
            {
                if !v.is_empty() {
                    out.formats.push(v.to_owned());
                }
            } else if matches!(lower.as_str(), "unread" | "is:unread") {
                out.status = Some(LibraryReadStatus::Unread);
            } else if matches!(lower.as_str(), "reading" | "is:reading") {
                out.status = Some(LibraryReadStatus::Reading);
            } else if matches!(lower.as_str(), "finished" | "is:finished") {
                out.status = Some(LibraryReadStatus::Finished);
            } else {
                rest.push(tok);
            }
        }
        out.free_text = rest.join(" ");
        out
    }

    pub(crate) fn matches_structured(&self, item: &LibraryItem) -> bool {
        if let Some(status) = self.status {
            let ok = match status {
                LibraryReadStatus::Unread => item.progress <= 0.001,
                LibraryReadStatus::Reading => item.progress > 0.001 && item.progress < 0.99,
                LibraryReadStatus::Finished => item.progress >= 0.99,
            };
            if !ok {
                return false;
            }
        }
        if !self.authors.is_empty() {
            let auth = match &item.kind {
                LibraryItemKind::Calibre { authors, .. } => authors.join(" ").to_ascii_lowercase(),
                LibraryItemKind::Local { .. } => return false,
            };
            if !self.authors.iter().all(|a| auth.contains(a.as_str())) {
                return false;
            }
        }
        if !self.series.is_empty() {
            let series = match &item.kind {
                LibraryItemKind::Calibre {
                    series_name: Some(s),
                    ..
                } => s.to_ascii_lowercase(),
                _ => String::new(),
            };
            if !self.series.iter().all(|s| series.contains(s.as_str())) {
                return false;
            }
        }
        if !self.formats.is_empty() {
            let has_fmt = self.formats.iter().all(|wanted| match &item.kind {
                LibraryItemKind::Calibre { formats, .. } => formats
                    .iter()
                    .any(|f| f.format.as_str().eq_ignore_ascii_case(wanted)),
                LibraryItemKind::Local { format, .. } => {
                    format.as_str().eq_ignore_ascii_case(wanted)
                }
            });
            if !has_fmt {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calibre_item(
        key: &str,
        title: &str,
        author: &str,
        series: Option<&str>,
        fmt: DocFormat,
        progress: f32,
    ) -> LibraryItem {
        LibraryItem::new(
            key.to_owned(),
            LibraryItemKind::Calibre {
                id: 1,
                title: title.to_owned(),
                authors: vec![author.to_owned()],
                series_name: series.map(str::to_owned),
                series_index: series.map(|_| 1.0),
                cover_path: None,
                formats: vec![LibraryFormat {
                    format: fmt,
                    path: PathBuf::from(format!("/tmp/{key}.{}", fmt.as_str())),
                }],
            },
            progress,
            0,
        )
    }

    #[test]
    fn structured_filter_tokens_combine_with_free_text() {
        let items = vec![
            calibre_item(
                "a",
                "Dune",
                "Frank Herbert",
                Some("Dune"),
                DocFormat::Epub,
                0.0,
            ),
            calibre_item(
                "b",
                "Foundation",
                "Isaac Asimov",
                Some("Foundation"),
                DocFormat::Pdf,
                0.5,
            ),
            calibre_item("c", "I, Robot", "Isaac Asimov", None, DocFormat::Epub, 1.0),
        ];
        let sections = vec![LibrarySection {
            name: "All".to_owned(),
            kind: SectionKind::Standalone,
            items: vec![0, 1, 2],
        }];
        let mut state = LibraryState::from_config(&crate::config::CalibreConfig {
            library_path: String::new(),
            format_priority: vec!["epub".to_owned()],
            default_mode: crate::config::LibraryViewMode::Grid,
            card_width: 160.0,
        });
        state.set_data(items, sections);

        for (query, expected) in [
            ("author:asimov", vec!["b", "c"]),
            ("series:dune", vec!["a"]),
            ("fmt:epub", vec!["a", "c"]),
            ("unread", vec!["a"]),
            ("reading", vec!["b"]),
            ("finished", vec!["c"]),
            ("author:asimov fmt:epub robot", vec!["c"]),
        ] {
            state.filter_query = query.to_owned();
            state.apply_filter();
            let got: Vec<&str> = state
                .visible_sections
                .iter()
                .flat_map(|s| s.items.iter().map(|&i| state.all_items[i].key.as_str()))
                .collect();
            assert_eq!(got, expected, "query={query:?}");
        }
    }
}
