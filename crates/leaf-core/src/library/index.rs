use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use super::calibre::parse_doc_format;
use super::{CalibreBookRecord, LibraryItem, LibraryItemKind, SectionKind, local_book_key};

use crate::analytics::AnalyticsEngine;
use crate::buffer::DocFormat;
use crate::store::SavedDocState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibrarySection {
    pub name: String,
    pub kind: SectionKind,
    pub items: Vec<usize>,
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

fn parse_doc_format_or_pdf(doc: &SavedDocState) -> DocFormat {
    parse_doc_format(&doc.format).unwrap_or_else(|| {
        tracing::warn!(
            path = %doc.canonical_path.display(),
            format = %doc.format,
            "unknown stored document format; defaulting to PDF"
        );
        DocFormat::Pdf
    })
}

fn progress_for_saved_doc(doc: &SavedDocState, covered_map: &HashMap<PathBuf, [usize; 3]>) -> f32 {
    if doc.total_pages > 0 {
        let format_slot = match parse_doc_format_or_pdf(doc) {
            DocFormat::Pdf => 0,
            DocFormat::Epub => 1,
            DocFormat::Cbz => 2,
        };
        if let Some(counts) = covered_map.get(&doc.canonical_path)
            && counts[format_slot] > 0
        {
            return (counts[format_slot] as f32 / doc.total_pages as f32).clamp(0.0, 1.0);
        }
        if doc.page.saturating_add(1) >= doc.total_pages {
            1.0
        } else {
            (doc.page as f32 / doc.total_pages as f32).clamp(0.0, 1.0)
        }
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
            // Key by lowercase only ("Saga"/"saga" are one series); display keeps first spelling.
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

    // Named series: alphabetical, then (series_index ASC, title ASC).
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

    // Standalone Calibre books (no series), title ASC.
    if !standalone_indices.is_empty() {
        standalone_indices.sort_by_cached_key(|&i| items[i].title().to_ascii_lowercase());
        sections.push(LibrarySection {
            name: "Standalone".to_owned(),
            kind: SectionKind::Standalone,
            items: standalone_indices,
        });
    }

    // Leaf Library last: non-Calibre rows sorted by last_opened DESC.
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
            let fmt = parse_doc_format_or_pdf(doc);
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

    tracing::debug!(
        items = items.len(),
        sections = sections.len(),
        "built library index"
    );
    (items, sections)
}
