use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::{DynamicImage, ImageFormat, imageops::FilterType};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Matcher, Utf32Str};
use rusqlite::{Connection, OpenFlags};

use crate::analytics::AnalyticsEngine;
use crate::buffer::{
    DocFormat, build_cbz_page_remap, open_doc_with_epub_cfg, rasterize_mupdf_page,
};
use crate::config::{CalibreConfig, EpubConfig, LibraryViewMode};
use crate::store::SavedDocState;

pub const LIBRARY_PADDING_H: f32 = 24.0;
pub const LIBRARY_CARD_GAP: f32 = 12.0;
pub const LIBRARY_SECTION_HEADER_H: f32 = 30.0;
pub const LIBRARY_CARD_META_H: f32 = 58.0;
pub const LIBRARY_LIST_ROW_H: f32 = 46.0;
pub const COVER_MAX_W: u32 = 240;
pub const COVER_MAX_H: u32 = 360;
pub const COVER_LRU_CAP: usize = 250;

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
    pub fn compute_search_haystack(kind: &LibraryItemKind) -> String {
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

    pub fn series_name(&self) -> Option<&str> {
        match &self.kind {
            LibraryItemKind::Calibre { series_name, .. } => series_name.as_deref(),
            LibraryItemKind::Local { .. } => None,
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

    pub fn preferred_format(&self, priority: &[String]) -> Option<&LibraryFormat> {
        match &self.kind {
            LibraryItemKind::Calibre { formats, .. } => {
                for want in priority {
                    let w = want.trim().to_ascii_uppercase();
                    if let Some(found) = formats.iter().find(|f| f.format.as_str() == w) {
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
            LibraryItemKind::Calibre { formats, .. } => {
                for want in priority {
                    let w = want.trim().to_ascii_uppercase();
                    if let Some(found) = formats.iter().find(|f| f.format.as_str() == w) {
                        return Some((found.format, found.path.clone()));
                    }
                }
                formats.first().map(|f| (f.format, f.path.clone()))
            }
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

    pub fn format_vol_number(idx: f64) -> String {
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

    pub fn list_volume_col(&self, section: SectionKind) -> String {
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

    fn search_haystack(&self) -> &str {
        &self.search_haystack
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibrarySection {
    pub name: String,
    pub kind: SectionKind,
    pub items: Vec<usize>,
}

fn parse_doc_format(ext_upper: &str) -> Option<DocFormat> {
    match ext_upper.trim().to_ascii_uppercase().as_str() {
        "PDF" => Some(DocFormat::Pdf),
        "EPUB" => Some(DocFormat::Epub),
        "CBZ" => Some(DocFormat::Cbz),
        _ => None,
    }
}

fn is_safe_relative_subpath(rel: &str) -> bool {
    let p = Path::new(rel);
    if p.is_absolute() {
        return false;
    }
    !p.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    })
}

/// Strictly read-only Calibre `metadata.db` loader (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`).
pub fn query_calibre_library(library_path: &Path) -> Result<Vec<CalibreBookRecord>, String> {
    if library_path.as_os_str().is_empty() {
        return Ok(Vec::new());
    }
    let root = crate::expand_tilde(library_path);
    let canon_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let db_path = root.join("metadata.db");
    if !db_path.exists() {
        return Ok(Vec::new());
    }

    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("failed to open {}: {e}", db_path.display()))?;

    let mut authors_by_book: HashMap<i64, Vec<String>> = HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT bal.book, a.name
                 FROM books_authors_link bal
                 JOIN authors a ON a.id = bal.author
                 ORDER BY bal.id ASC",
            )
            .map_err(|e| format!("calibre authors query failed: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| format!("calibre authors map failed: {e}"))?;
        for (book_id, name) in rows.flatten() {
            authors_by_book.entry(book_id).or_default().push(name);
        }
    }

    let mut formats_by_book: HashMap<i64, Vec<(DocFormat, String)>> = HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT d.book, UPPER(d.format), d.name
                 FROM data d
                 WHERE UPPER(d.format) IN ('PDF', 'EPUB', 'CBZ')",
            )
            .map_err(|e| format!("calibre data query failed: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| format!("calibre data map failed: {e}"))?;
        for (book_id, fmt_upper, file_stem) in rows.flatten() {
            if let Some(fmt) = parse_doc_format(&fmt_upper) {
                formats_by_book
                    .entry(book_id)
                    .or_default()
                    .push((fmt, file_stem));
            }
        }
    }

    let mut books = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT b.id, b.title, b.path, b.series_index, s.name
                 FROM books b
                 LEFT JOIN books_series_link bsl ON bsl.book = b.id
                 LEFT JOIN series s ON s.id = bsl.series",
            )
            .map_err(|e| format!("calibre books query failed: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<f64>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })
            .map_err(|e| format!("calibre books map failed: {e}"))?;

        for (id, title, rel_path, series_index, series_name) in rows.flatten() {
            let Some(raw_fmts) = formats_by_book.remove(&id) else {
                continue;
            };
            if !is_safe_relative_subpath(&rel_path) {
                continue;
            }
            let book_dir = root.join(&rel_path);
            let mut formats = Vec::with_capacity(raw_fmts.len());
            for (fmt, stem) in raw_fmts {
                if !is_safe_relative_subpath(&stem) {
                    continue;
                }
                let ext = fmt.as_str().to_ascii_lowercase();
                let fpath = book_dir.join(format!("{stem}.{ext}"));
                let resolved = std::fs::canonicalize(&fpath).unwrap_or(fpath);
                if !resolved.starts_with(&canon_root) {
                    continue;
                }
                formats.push(LibraryFormat {
                    format: fmt,
                    path: resolved,
                });
            }
            if formats.is_empty() {
                continue;
            }
            let cover_candidate = book_dir.join("cover.jpg");
            let cover_path = std::fs::canonicalize(&cover_candidate)
                .ok()
                .filter(|c| c.starts_with(&canon_root));
            let series_clean = series_name.and_then(|s| {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_owned())
            });
            books.push(CalibreBookRecord {
                id,
                title,
                authors: authors_by_book.remove(&id).unwrap_or_default(),
                series_name: series_clean.clone(),
                series_index: series_clean.as_ref().and(series_index),
                cover_path,
                formats,
            });
        }
    }

    Ok(books)
}

#[derive(Clone, Copy, PartialEq)]
struct TotalF64(f64);
impl Eq for TotalF64 {}
impl PartialOrd for TotalF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for TotalF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

fn progress_for_saved_doc(doc: &SavedDocState, covered_map: &HashMap<PathBuf, [usize; 3]>) -> f32 {
    if doc.total_pages > 0 {
        let fmt_slot = match parse_doc_format(&doc.format).unwrap_or(DocFormat::Pdf) {
            DocFormat::Pdf => 0,
            DocFormat::Epub => 1,
            DocFormat::Cbz => 2,
        };
        if let Some(counts) = covered_map.get(&doc.canonical_path)
            && counts[fmt_slot] > 0
        {
            return (counts[fmt_slot] as f32 / doc.total_pages as f32).clamp(0.0, 1.0);
        }
        (doc.page as f32 / doc.total_pages as f32).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

pub fn build_library_items_and_sections(
    calibre_books: Vec<CalibreBookRecord>,
    saved_docs: &HashMap<PathBuf, SavedDocState>,
    analytics: &AnalyticsEngine,
) -> (Vec<LibraryItem>, Vec<LibrarySection>) {
    let covered_map = analytics.covered_pages_by_path();
    let mut items = Vec::with_capacity(calibre_books.len() + saved_docs.len());
    let mut calibre_paths: HashSet<PathBuf> = HashSet::with_capacity(calibre_books.len());
    let mut series_groups: BTreeMap<String, (String, Vec<usize>)> = BTreeMap::new();
    let mut standalone_indices: Vec<usize> = Vec::new();

    for book in calibre_books {
        let mut best_progress = 0.0_f32;
        let mut best_last_opened = 0_i64;
        for f in &book.formats {
            calibre_paths.insert(f.path.clone());
            if let Some(saved) = saved_docs.get(&f.path) {
                let p = progress_for_saved_doc(saved, &covered_map);
                if p > best_progress {
                    best_progress = p;
                }
                if saved.last_opened > best_last_opened {
                    best_last_opened = saved.last_opened;
                }
            }
        }
        let series_name_opt = book.series_name.clone();
        let idx = items.len();
        items.push(LibraryItem::new(
            format!("calibre:{}", book.id),
            LibraryItemKind::Calibre {
                id: book.id,
                title: book.title,
                authors: book.authors,
                series_name: book.series_name,
                series_index: book.series_index,
                cover_path: book.cover_path,
                formats: book.formats,
            },
            best_progress,
            best_last_opened,
        ));

        if let Some(sname) = series_name_opt {
            // Key by lowercase only: "Saga"/"saga" are one series
            // (display name = first-seen spelling).
            series_groups
                .entry(sname.to_lowercase())
                .or_insert_with(|| (sname.clone(), Vec::new()))
                .1
                .push(idx);
        } else {
            standalone_indices.push(idx);
        }
    }

    let mut sections = Vec::new();

    // 1. Named Calibre Series (alphabetical case-insensitive; (series_index ASC, title ASC))
    for (_, (series_display, mut idxs)) in series_groups {
        idxs.sort_by_cached_key(|&i| {
            let item = &items[i];
            (
                TotalF64(item.series_index().unwrap_or(f64::MAX)),
                item.title().to_ascii_lowercase(),
            )
        });
        sections.push(LibrarySection {
            name: series_display,
            kind: SectionKind::NamedSeries,
            items: idxs,
        });
    }

    // 2. Standalone (Calibre books with no series, title ASC)
    if !standalone_indices.is_empty() {
        standalone_indices.sort_by_cached_key(|&i| items[i].title().to_ascii_lowercase());
        sections.push(LibrarySection {
            name: "Standalone".to_owned(),
            kind: SectionKind::Standalone,
            items: standalone_indices,
        });
    }

    // 3. Leaf Library (Always Last: non-Calibre rows sorted by last_opened DESC)
    let mut local_docs: Vec<&SavedDocState> = saved_docs
        .values()
        .filter(|doc| !calibre_paths.contains(&doc.canonical_path))
        .collect();
    local_docs.sort_by(|a, b| {
        b.last_opened
            .cmp(&a.last_opened)
            .then_with(|| a.canonical_path.cmp(&b.canonical_path))
    });

    if !local_docs.is_empty() {
        let mut local_indices = Vec::with_capacity(local_docs.len());
        for doc in local_docs {
            let idx = items.len();
            let fmt = parse_doc_format(&doc.format).unwrap_or(DocFormat::Pdf);
            let prog = progress_for_saved_doc(doc, &covered_map);
            items.push(LibraryItem::new(
                local_book_key(&doc.canonical_path),
                LibraryItemKind::Local {
                    path: doc.canonical_path.clone(),
                    title: doc.title.clone(),
                    format: fmt,
                    missing_on_disk: !doc.canonical_path.exists(),
                },
                prog,
                doc.last_opened,
            ));
            local_indices.push(idx);
        }
        sections.push(LibrarySection {
            name: "Leaf Library".to_owned(),
            kind: SectionKind::LeafLibrary,
            items: local_indices,
        });
    }

    (items, sections)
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
    pub preferred_col: usize,
    pub scroll_y: f32,
    pub filter_query: String,
    pub filter_editing: bool,
    pub filter_locked: bool,
    /// (query, locked) captured when editing began; Esc restores it.
    pub filter_saved: Option<(String, bool)>,
    pub loading: bool,
    key_to_idx: HashMap<String, usize>,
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
            card_width: cfg.card_width.clamp(110.0, 280.0),
            selected_key: None,
            preferred_col: 0,
            scroll_y: 0.0,
            filter_query: String::new(),
            filter_editing: false,
            filter_locked: false,
            filter_saved: None,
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
        for (sec_idx, sec) in self.visible_sections.iter().enumerate() {
            for (pos, &item_idx) in sec.items.iter().enumerate() {
                if let Some(slot) = self.visible_pos_by_idx.get_mut(item_idx) {
                    *slot = Some((sec_idx, pos));
                }
            }
        }
    }

    pub fn set_data(&mut self, items: Vec<LibraryItem>, sections: Vec<LibrarySection>) {
        self.all_items = items;
        self.all_sections = sections;
        self.loading = false;
        self.rebuild_key_index();
        self.apply_filter();
    }

    pub fn cols_for_width(&self, pane_w: f32) -> usize {
        match self.view_mode {
            LibraryViewMode::Grid => ((pane_w - LIBRARY_PADDING_H)
                / (self.card_width + LIBRARY_CARD_GAP))
                .floor()
                .max(1.0) as usize,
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
            Some(format!(
                "FILTER: \"{}\" ({})",
                self.filter_query,
                self.total_visible_items()
            ))
        }
    }

    pub fn apply_filter(&mut self) {
        let q = self.filter_query.trim();
        if q.is_empty() {
            self.visible_sections = self.all_sections.clone();
        } else {
            let mut matcher = Matcher::new(nucleo_matcher::Config::DEFAULT);
            let pat = Pattern::parse(q, CaseMatching::Ignore, Normalization::Smart);
            let mut matched_set: HashSet<usize> = HashSet::new();
            let mut buf = Vec::new();
            for (idx, item) in self.all_items.iter().enumerate() {
                let hay = item.search_haystack();
                buf.clear();
                let u32_hay = Utf32Str::new(hay, &mut buf);
                if pat.score(u32_hay, &mut matcher).is_some() {
                    matched_set.insert(idx);
                }
            }
            self.visible_sections = self
                .all_sections
                .iter()
                .filter_map(|sec| {
                    let filtered: Vec<usize> = sec
                        .items
                        .iter()
                        .copied()
                        .filter(|idx| matched_set.contains(idx))
                        .collect();
                    if filtered.is_empty() {
                        None
                    } else {
                        Some(LibrarySection {
                            name: sec.name.clone(),
                            kind: sec.kind,
                            items: filtered,
                        })
                    }
                })
                .collect();
        }

        self.rebuild_visible_positions();
        self.layout_rev = self.layout_rev.wrapping_add(1);
        *self.flat_rows_cache.borrow_mut() = None;

        // Preserve selected item if still visible; otherwise select first visible item.
        if self.visible_sections.is_empty() {
            self.scroll_y = 0.0;
        }
        if let Some(sel) = &self.selected_key
            && let Some(&idx) = self.key_to_idx.get(sel)
            && self.visible_pos_by_idx.get(idx).and_then(|o| *o).is_some()
        {
            return;
        }
        self.selected_key = self
            .visible_sections
            .first()
            .and_then(|s| s.items.first())
            .map(|&i| self.all_items[i].key.clone());
        self.preferred_col = 0;
        if self.selected_key.is_none() {
            self.scroll_y = 0.0;
        }
    }

    pub fn clear_filter(&mut self) {
        self.filter_query.clear();
        self.filter_editing = false;
        self.filter_locked = false;
        self.filter_saved = None;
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
            return Arc::clone(&cached.rows);
        }

        let mut out = Vec::new();
        let mut y = 8.0_f32;
        let row_h = match self.view_mode {
            LibraryViewMode::Grid => self.grid_card_height() + LIBRARY_CARD_GAP,
            LibraryViewMode::List => LIBRARY_LIST_ROW_H,
        };

        for sec in &self.visible_sections {
            if sec.items.is_empty() {
                continue;
            }
            y += LIBRARY_SECTION_HEADER_H;
            if self.view_mode == LibraryViewMode::Grid {
                y += 8.0;
            }
            for (r_idx, chunk) in sec.items.chunks(cols).enumerate() {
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
        let rows = Arc::new(out);
        *self.flat_rows_cache.borrow_mut() = Some(CachedFlatRows {
            rev: self.layout_rev,
            cols,
            view_mode: self.view_mode,
            card_w_bits,
            rows: Arc::clone(&rows),
        });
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
        let sel = self.selected_key.as_deref()?;
        let &item_idx = self.key_to_idx.get(sel)?;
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
            self.preferred_col = pos % cols.max(1);
            self.ensure_cursor_visible(pane_w, pane_h);
            return true;
        }
        false
    }

    /// Clamp scroll into range without moving it toward the cursor
    /// (used when restoring parked state at a possibly-new pane size).
    pub fn clamp_scroll(&mut self, pane_w: f32, pane_h: f32) {
        let filter_bar_h = if self.filter_editing { 28.0 } else { 0.0 };
        let eff_h = (pane_h - filter_bar_h).max(40.0);
        let max_scroll = (self.total_content_height(pane_w) - eff_h).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
    }

    pub fn ensure_cursor_visible(&mut self, pane_w: f32, pane_h: f32) {
        let filter_bar_h = if self.filter_editing { 28.0 } else { 0.0 };
        let eff_h = (pane_h - filter_bar_h).max(40.0);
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
                self.preferred_col = 0;
                self.ensure_cursor_visible(pane_w, pane_h);
            }
            return;
        }
        if c.col_in_section > 0 {
            let sec = &self.visible_sections[c.section_idx];
            let target_pos = c.row_in_section * cols + (c.col_in_section - 1);
            if let Some(&idx) = sec.items.get(target_pos) {
                self.select_item_index(idx);
                self.preferred_col = c.col_in_section - 1;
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
        let sec = &self.visible_sections[c.section_idx];
        let next_col = c.col_in_section + 1;
        if next_col < cols {
            let target_pos = c.row_in_section * cols + next_col;
            if let Some(&idx) = sec.items.get(target_pos) {
                self.select_item_index(idx);
                self.preferred_col = next_col;
                self.ensure_cursor_visible(pane_w, pane_h);
            }
        }
        false
    }

    /// `j`: 2D ragged grid down preserving `preferred_col` across series boundaries; row down in List.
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
        let target_col = self.preferred_col.min(target_row.items.len() - 1);
        self.select_item_index(target_row.items[target_col]);
        self.ensure_cursor_visible(pane_w, pane_h);
    }

    /// `k`: 2D ragged grid up preserving `preferred_col` across series boundaries; row up in List.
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
        let target_col = self.preferred_col.min(target_row.items.len() - 1);
        self.select_item_index(target_row.items[target_col]);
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
            self.preferred_col = 0;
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
            self.preferred_col = 0;
            self.ensure_cursor_visible(pane_w, pane_h);
        }
    }

    fn all_visible_flat_items(&self) -> Vec<(usize, usize)> {
        let cols = 1usize; // Flat linear index helper
        let _ = cols;
        let mut out = Vec::new();
        for sec in &self.visible_sections {
            for &idx in &sec.items {
                out.push((idx, sec.items.len()));
            }
        }
        out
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
                    self.preferred_col = c.col_in_section;
                }
                self.ensure_cursor_visible(pane_w, pane_h);
            }
            return;
        }
        if let Some(&first) = self.visible_sections.first().and_then(|s| s.items.first()) {
            self.select_item_index(first);
            self.preferred_col = 0;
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
                self.preferred_col = c.col_in_section;
            }
            self.ensure_cursor_visible(pane_w, pane_h);
        }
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
        let _ = self.all_visible_flat_items();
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
            let col = self.preferred_col.min(row.items.len() - 1);
            self.select_item_index(row.items[col]);
        }
    }

    pub fn toggle_view_mode(&mut self, pane_w: f32, pane_h: f32) {
        self.view_mode = match self.view_mode {
            LibraryViewMode::Grid => LibraryViewMode::List,
            LibraryViewMode::List => LibraryViewMode::Grid,
        };
        let cols = self.cols_for_width(pane_w);
        if let Some(c) = self.selected_coords(cols) {
            self.preferred_col = c.col_in_section;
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
            self.preferred_col = c.col_in_section;
        }
        self.ensure_cursor_visible(pane_w, pane_h);
    }

    pub fn remove_local_item(&mut self, path: &Path) {
        let target_key = local_book_key(path);
        let Some(pos) = self.all_items.iter().position(|i| i.key == target_key) else {
            return;
        };
        // Neighbor in visible order: the following item, else the
        // preceding one (never a jump to the first visible item).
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
                // `visible` excludes pos, so visible[vpos] is the item
                // after it and visible[vpos-1] the one before.
                visible
                    .get(vpos)
                    .or_else(|| vpos.checked_sub(1).and_then(|p| visible.get(p)))
            })
            .map(|&i| self.all_items[i].key.clone());
        self.all_items.remove(pos);
        for sec in &mut self.all_sections {
            sec.items.retain(|&i| i != pos);
            for idx in &mut sec.items {
                if *idx > pos {
                    *idx -= 1;
                }
            }
        }
        self.all_sections.retain(|s| !s.items.is_empty());
        self.rebuild_key_index();
        if self.selected_key.as_deref() == Some(target_key.as_str()) {
            self.selected_key = next_key;
        }
        self.apply_filter();
    }
}

/// Library key for a local document. Valid-UTF-8 paths keep the legacy
/// `local:<path>` key; invalid-byte paths hex-encode their raw bytes so
/// distinct files can never collide through lossy conversion.
pub fn local_book_key(path: &Path) -> String {
    // Paths starting with U+0001 also take the hex form (reserved
    // marker), so hex keys can never collide with a literal valid key.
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

#[derive(Debug, Clone)]
pub struct CachedCover {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

#[derive(Debug, Default)]
pub struct CoverCache {
    entries: HashMap<String, CachedCover>,
    lru: VecDeque<String>,
    in_flight: HashSet<String>,
    failed: HashSet<String>,
}

impl CoverCache {
    pub fn get(&mut self, key: &str) -> Option<&CachedCover> {
        self.touch(key);
        self.entries.get(key)
    }

    pub fn touch(&mut self, key: &str) {
        if self.entries.contains_key(key) {
            self.lru.retain(|k| k != key);
            self.lru.push_back(key.to_owned());
        }
    }

    pub fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &CachedCover)> {
        self.entries.iter()
    }

    pub fn is_in_flight_or_failed(&self, key: &str) -> bool {
        self.in_flight.contains(key) || self.failed.contains(key)
    }

    pub fn mark_in_flight(&mut self, key: String) {
        self.in_flight.insert(key);
    }

    pub fn unmark_in_flight(&mut self, key: &str) {
        self.in_flight.remove(key);
    }

    pub fn mark_failed(&mut self, key: &str) {
        self.in_flight.remove(key);
        self.failed.insert(key.to_owned());
    }

    pub fn insert(&mut self, key: String, cover: CachedCover) -> Vec<String> {
        self.in_flight.remove(&key);
        self.failed.remove(&key);
        self.lru.retain(|k| k != &key);
        self.lru.push_back(key.clone());
        self.entries.insert(key, cover);

        let mut evicted = Vec::new();
        while self.entries.len() > COVER_LRU_CAP {
            if let Some(oldest) = self.lru.pop_front() {
                if self.entries.remove(&oldest).is_some() {
                    evicted.push(oldest);
                }
            } else {
                break;
            }
        }
        evicted
    }

    pub fn remove(&mut self, key: &str) {
        self.entries.remove(key);
        self.lru.retain(|k| k != key);
        self.failed.remove(key);
        self.in_flight.remove(key);
    }

    /// Drop cached covers + failure marks (in-flight jobs keep their
    /// slots and reinsert fresh results). Used on library reload so a
    /// replaced cover file / transient failure cannot serve forever.
    pub fn clear_all(&mut self) {
        self.entries.clear();
        self.lru.clear();
        self.failed.clear();
    }
}

pub fn leaf_cover_cache_path(covers_dir: &Path, doc_path: &Path) -> PathBuf {
    // Raw path bytes so distinct non-UTF8 paths cannot collide via lossy
    // conversion; nanosecond mtime so same-second replacements differ.
    // (Linux-only project: OsStrExt is always available.)
    let path_bytes = std::os::unix::ffi::OsStrExt::as_bytes(doc_path.as_os_str());
    let mut hash_input = path_bytes.to_vec();
    if let Ok(metadata) = std::fs::metadata(doc_path) {
        let mtime_nanos = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        hash_input.extend_from_slice(&mtime_nanos.to_be_bytes());
        hash_input.extend_from_slice(&metadata.len().to_be_bytes());
    }
    let hash = blake3::hash(&hash_input).to_hex();
    covers_dir.join(format!("{hash}.jpg"))
}

fn resize_dyn_image_rgba(img: DynamicImage) -> (u32, u32, Arc<[u8]>) {
    let (w, h) = (img.width(), img.height());
    let resized = if w > COVER_MAX_W || h > COVER_MAX_H {
        img.resize(COVER_MAX_W, COVER_MAX_H, FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let rw = rgba.width();
    let rh = rgba.height();
    (rw, rh, Arc::from(rgba.into_raw()))
}

pub fn load_or_generate_cover(
    item_key: &str,
    calibre_cover: Option<&Path>,
    doc_fallback: Option<(DocFormat, &Path)>,
    covers_dir: &Path,
    epub_cfg: &EpubConfig,
) -> Result<Option<CachedCover>, String> {
    let _ = item_key;
    // Disk thumbnail first, keyed by the actual cover source so a replaced
    // `cover.jpg` changes the key instead of serving the stale thumbnail.
    let cache_key_path = calibre_cover
        .filter(|p| p.exists())
        .or_else(|| doc_fallback.map(|(_, p)| p).filter(|p| p.exists()));
    if let Some(key_path) = cache_key_path
        && let Ok(img) = image::open(leaf_cover_cache_path(covers_dir, key_path))
    {
        let (width, height, rgba) = resize_dyn_image_rgba(img);
        return Ok(Some(CachedCover {
            width,
            height,
            rgba,
        }));
    }

    // 1. Direct Calibre `cover.jpg` path
    if let Some(cpath) = calibre_cover
        && cpath.exists()
        && let Ok(img) = image::open(cpath)
    {
        let (width, height, rgba) = resize_dyn_image_rgba(img);
        if let Some(rgba_img) = image::RgbaImage::from_raw(width, height, rgba.to_vec()) {
            let _ = std::fs::create_dir_all(covers_dir);
            let rgb = DynamicImage::ImageRgba8(rgba_img).to_rgb8();
            let _ =
                rgb.save_with_format(&leaf_cover_cache_path(covers_dir, cpath), ImageFormat::Jpeg);
        }
        return Ok(Some(CachedCover {
            width,
            height,
            rgba,
        }));
    }

    let Some((format, doc_path)) = doc_fallback else {
        return Ok(None);
    };
    if !doc_path.exists() {
        return Ok(None);
    }

    let cache_path = leaf_cover_cache_path(covers_dir, doc_path);
    if cache_path.exists()
        && let Ok(img) = image::open(&cache_path)
    {
        let (width, height, rgba) = resize_dyn_image_rgba(img);
        return Ok(Some(CachedCover {
            width,
            height,
            rgba,
        }));
    }

    // Cache miss: MuPDF render page 0 (respecting `.cbz` natural-sort `page_remap`)
    let mu_idx = if format == DocFormat::Cbz {
        build_cbz_page_remap(doc_path)
            .ok()
            .and_then(|idx| idx.page_remap.first().copied())
            .unwrap_or(0)
    } else {
        0
    };
    let doc = open_doc_with_epub_cfg(doc_path, format, epub_cfg).map_err(|e| e.to_string())?;
    let page = doc.load_page(mu_idx as i32).map_err(|e| e.to_string())?;
    let bounds = page.bounds().map_err(|e| e.to_string())?;
    let bw = bounds.width().max(1.0);
    let bh = bounds.height().max(1.0);
    let scale = (COVER_MAX_W as f32 / bw)
        .min(COVER_MAX_H as f32 / bh)
        .min(4.0);
    let tw = ((bw * scale).round() as u32).clamp(1, COVER_MAX_W);
    let th = ((bh * scale).round() as u32).clamp(1, COVER_MAX_H);

    let Some(rgba) = rasterize_mupdf_page(&doc, mu_idx, tw, th, &|| false, &mut None, &|_| {})
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };

    if let Some(rgba_img) = image::RgbaImage::from_raw(tw, th, rgba.clone()) {
        let _ = std::fs::create_dir_all(covers_dir);
        let rgb = DynamicImage::ImageRgba8(rgba_img).to_rgb8();
        let _ = rgb.save_with_format(&cache_path, ImageFormat::Jpeg);
    }

    Ok(Some(CachedCover {
        width: tw,
        height: th,
        rgba: Arc::from(rgba),
    }))
}
