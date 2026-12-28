use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Highlight accent color mapped to the active Base16 theme palette.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HighlightColor {
    #[default]
    Yellow,
    Green,
    Blue,
    Red,
    Purple,
}

impl HighlightColor {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "yellow" | "1" | "base0a" => Some(Self::Yellow),
            "green" | "2" | "base0b" => Some(Self::Green),
            "blue" | "3" | "base0d" => Some(Self::Blue),
            "red" | "pink" | "4" | "base08" => Some(Self::Red),
            "purple" | "magenta" | "5" | "base0e" => Some(Self::Purple),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Red => "red",
            Self::Purple => "purple",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Yellow => Self::Green,
            Self::Green => Self::Blue,
            Self::Blue => Self::Red,
            Self::Red => Self::Purple,
            Self::Purple => Self::Yellow,
        }
    }
}

/// A highlight before the store assigns its id.
#[derive(Debug, Clone)]
pub struct NewHighlight {
    pub doc_path: PathBuf,
    pub page: u32,
    pub rects: Vec<[f32; 4]>,
    pub text: String,
    pub note: String,
    pub color: HighlightColor,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HighlightEntry {
    pub id: u64,
    pub doc_path: PathBuf,
    pub page: u32,
    pub rects: Vec<[f32; 4]>,
    pub text: String,
    pub note: String,
    #[serde(default)]
    pub color: HighlightColor,
    pub created_at: i64,
}

/// In-memory highlight cache synced to SQLite `state.db` through `StoreHandle`.
#[derive(Debug, Clone)]
pub struct HighlightStore {
    entries: Vec<HighlightEntry>,
    next_id: u64,
}

impl HighlightStore {
    pub fn from_entries(entries: Vec<HighlightEntry>) -> Self {
        let next_id = entries
            .iter()
            .map(|e| e.id.saturating_add(1))
            .max()
            .unwrap_or(1);
        Self { entries, next_id }
    }

    fn allocate_id(&mut self, created_at: i64) -> u64 {
        let pid = std::process::id();
        loop {
            let seq = self.next_id;
            self.next_id = self.next_id.saturating_add(1);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let mut hasher = blake3::Hasher::new();
            hasher.update(&pid.to_le_bytes());
            hasher.update(&seq.to_le_bytes());
            hasher.update(&created_at.to_le_bytes());
            hasher.update(&nanos.to_le_bytes());
            let hash = hasher.finalize();
            let raw = u64::from_le_bytes(hash.as_bytes()[..8].try_into().unwrap_or([1; 8]));
            // Keep bit 63 clear so `id as i64` stays strictly positive in SQLite.
            let candidate = (raw & i64::MAX as u64).max(1);
            if !self.entries.iter().any(|e| e.id == candidate) {
                return candidate;
            }
        }
    }

    pub fn add(
        &mut self,
        doc_path: PathBuf,
        page: u32,
        rects: Vec<[f32; 4]>,
        text: String,
        note: String,
        created_at: i64,
    ) -> HighlightEntry {
        self.add_with_color(
            NewHighlight {
                doc_path,
                page,
                rects,
                text,
                note,
                color: HighlightColor::Yellow,
            },
            created_at,
        )
    }

    pub fn add_with_color(&mut self, new: NewHighlight, created_at: i64) -> HighlightEntry {
        let NewHighlight {
            doc_path,
            page,
            rects,
            text,
            note,
            color,
        } = new;
        let id = self.allocate_id(created_at);
        let rect_count = rects.len();
        let entry = HighlightEntry {
            id,
            doc_path,
            page,
            rects,
            text,
            note,
            color,
            created_at,
        };
        tracing::debug!(
            id,
            path = %entry.doc_path.display(),
            page,
            color = ?color,
            rect_count,
            "added highlight"
        );
        self.entries.push(entry.clone());
        entry
    }

    pub fn delete(&mut self, id: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        let deleted = self.entries.len() < before;
        tracing::debug!(id, deleted, "deleted highlight");
        deleted
    }

    pub fn remove_last_on_page(&mut self, doc_path: &Path, page: u32) -> Option<HighlightEntry> {
        let pos = self
            .entries
            .iter()
            .rposition(|e| e.doc_path == doc_path && e.page == page)?;
        Some(self.entries.remove(pos))
    }

    /// Update the color of the last highlight on `page`, returning the new entry.
    pub fn set_color_last_on_page(
        &mut self,
        doc_path: &Path,
        page: u32,
        color: Option<HighlightColor>,
    ) -> Option<HighlightEntry> {
        let pos = self
            .entries
            .iter()
            .rposition(|e| e.doc_path == doc_path && e.page == page)?;
        let entry = &mut self.entries[pos];
        let prev_color = entry.color;
        entry.color = color.unwrap_or_else(|| entry.color.next());
        tracing::debug!(
            id = entry.id,
            path = %doc_path.display(),
            page,
            prev_color = ?prev_color,
            new_color = ?entry.color,
            "updated highlight color"
        );
        Some(entry.clone())
    }

    pub fn for_doc(&self, doc_path: &Path) -> Vec<HighlightEntry> {
        let mut out: Vec<HighlightEntry> = self
            .entries
            .iter()
            .filter(|e| e.doc_path == doc_path)
            .cloned()
            .collect();
        out.sort_by_key(|e| (e.page, e.created_at, e.id));
        out
    }

    pub fn all(&self) -> &[HighlightEntry] {
        &self.entries
    }

    pub fn purge_path(&mut self, doc_path: &Path) {
        self.entries.retain(|e| e.doc_path != doc_path);
    }

    pub fn rects_for_page(&self, doc_path: &Path, page: u32) -> Vec<[f32; 4]> {
        self.entries
            .iter()
            .filter(|e| e.doc_path == doc_path && e.page == page)
            .flat_map(|e| e.rects.iter().copied())
            .collect()
    }

    pub fn colored_rects_for_page(
        &self,
        doc_path: &Path,
        page: u32,
    ) -> Vec<([f32; 4], HighlightColor)> {
        self.entries
            .iter()
            .filter(|e| e.doc_path == doc_path && e.page == page)
            .flat_map(|e| e.rects.iter().map(move |&r| (r, e.color)))
            .collect()
    }

    pub fn for_doc_color(
        &self,
        doc_path: &Path,
        color: Option<HighlightColor>,
    ) -> Vec<HighlightEntry> {
        let mut out: Vec<HighlightEntry> = self
            .entries
            .iter()
            .filter(|e| e.doc_path == doc_path && color.is_none_or(|c| e.color == c))
            .cloned()
            .collect();
        out.sort_by_key(|e| (e.page, e.created_at, e.id));
        out
    }

    pub fn export_markdown(&self, doc_path: &Path, title: &str) -> String {
        self.export_markdown_filtered(doc_path, title, None)
    }

    pub fn export_markdown_filtered(
        &self,
        doc_path: &Path,
        title: &str,
        color: Option<HighlightColor>,
    ) -> String {
        let items = self.for_doc_color(doc_path, color);
        tracing::debug!(
            path = %doc_path.display(),
            color = ?color,
            count = items.len(),
            "exported highlights to markdown"
        );
        let mut out = format!("# {title}\n");
        for entry in items {
            out.push_str(&format!(
                "\n### Page {} ({})\n\n",
                entry.page + 1,
                entry.color.label()
            ));
            for line in entry.text.lines() {
                out.push_str(&format!("> {line}\n"));
            }
            if !entry.note.trim().is_empty() {
                out.push_str(&format!("\n- Note: {}\n", entry.note.trim()));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_reload_delete_and_export_markdown() {
        let doc = PathBuf::from("/tmp/book.pdf");

        let mut store = HighlightStore::from_entries(Vec::new());
        let h1 = store.add(
            doc.clone(),
            2,
            vec![[0.1, 0.2, 0.8, 0.25]],
            "Quoted sentence.".to_owned(),
            "Important point".to_owned(),
            100,
        );
        let _h2 = store.add(
            doc.clone(),
            0,
            vec![[0.1, 0.1, 0.5, 0.15]],
            "Earlier quote.".to_owned(),
            String::new(),
            101,
        );

        let reloaded = HighlightStore::from_entries(store.all().to_vec());
        let items = reloaded.for_doc(&doc);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].page, 0);
        assert_eq!(items[1].page, 2);
        assert_eq!(reloaded.rects_for_page(&doc, 2).len(), 1);

        let md = reloaded.export_markdown(&doc, "Book");
        assert!(md.contains("# Book"));
        assert!(md.contains("### Page 1"));
        assert!(md.contains("> Earlier quote."));
        assert!(md.contains("### Page 3"));
        assert!(md.contains("- Note: Important point"));

        assert!(store.delete(h1.id));
        assert_eq!(
            HighlightStore::from_entries(store.all().to_vec())
                .for_doc(&doc)
                .len(),
            1
        );
    }

    #[test]
    fn same_page_highlights_sort_by_created_at_with_positive_ids() {
        let mut store = HighlightStore::from_entries(Vec::new());
        let doc = PathBuf::from("/tmp/order.pdf");
        let h1 = store.add(doc.clone(), 0, vec![], "first".into(), String::new(), 10);
        let h2 = store.add(doc.clone(), 0, vec![], "second".into(), String::new(), 20);
        let h3 = store.add(doc.clone(), 0, vec![], "third".into(), String::new(), 30);
        assert!(h1.id > 0 && h1.id <= i64::MAX as u64);
        assert!(h2.id > 0 && h2.id <= i64::MAX as u64);
        assert!(h3.id > 0 && h3.id <= i64::MAX as u64);

        let ordered: Vec<String> = store.for_doc(&doc).into_iter().map(|e| e.text).collect();
        assert_eq!(ordered, vec!["first", "second", "third"]);
    }
}
