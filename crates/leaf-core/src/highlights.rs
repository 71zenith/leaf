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

#[derive(Debug, Default, Serialize, Deserialize)]
struct HighlightFile {
    next_id: u64,
    entries: Vec<HighlightEntry>,
}

/// Persistent JSON store for document highlights and short notes.
#[derive(Debug, Clone)]
pub struct HighlightStore {
    path: PathBuf,
    entries: Vec<HighlightEntry>,
    next_id: u64,
}

impl HighlightStore {
    pub fn load(path: PathBuf) -> Self {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self {
                path,
                entries: Vec::new(),
                next_id: 1,
            };
        };
        let parsed = serde_json::from_str::<HighlightFile>(&raw).unwrap_or_default();
        let next_id = parsed
            .next_id
            .max(parsed.entries.iter().map(|e| e.id + 1).max().unwrap_or(1));
        Self {
            path,
            entries: parsed.entries,
            next_id,
        }
    }

    pub fn save(&self) {
        let file = HighlightFile {
            next_id: self.next_id,
            entries: self.entries.clone(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&file) {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&self.path, json);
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
        let id = self.next_id;
        self.next_id += 1;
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
        self.entries.push(entry.clone());
        self.save();
        entry
    }

    pub fn delete(&mut self, id: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        let removed = self.entries.len() < before;
        if removed {
            self.save();
        }
        removed
    }

    pub fn remove_last_on_page(&mut self, doc_path: &Path, page: u32) -> Option<HighlightEntry> {
        let pos = self
            .entries
            .iter()
            .rposition(|e| e.doc_path == doc_path && e.page == page)?;
        let entry = self.entries.remove(pos);
        self.save();
        Some(entry)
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
        entry.color = color.unwrap_or_else(|| entry.color.next());
        let updated = entry.clone();
        self.save();
        Some(updated)
    }

    pub fn for_doc(&self, doc_path: &Path) -> Vec<HighlightEntry> {
        let mut out: Vec<HighlightEntry> = self
            .entries
            .iter()
            .filter(|e| e.doc_path == doc_path)
            .cloned()
            .collect();
        out.sort_by_key(|e| (e.page, e.id));
        out
    }

    pub fn all(&self) -> &[HighlightEntry] {
        &self.entries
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
        out.sort_by_key(|e| (e.page, e.id));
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
    fn add_persist_reload_delete_and_export_markdown() {
        let dir = tempfile::TempDir::new().unwrap();
        let store_path = dir.path().join("highlights.json");
        let doc = PathBuf::from("/tmp/book.pdf");

        let mut store = HighlightStore::load(store_path.clone());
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

        let reloaded = HighlightStore::load(store_path);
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
            HighlightStore::load(store.path.clone()).for_doc(&doc).len(),
            1
        );
    }
}
