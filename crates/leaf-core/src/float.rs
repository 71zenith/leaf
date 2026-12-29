//! Scoped `FloatSurfaceState` overlays (link peeks, text cards, settings menu, stats, dict).

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use zip::ZipArchive;

use crate::buffer::BufferId;
use crate::dict::LookupResult;
use crate::pane::PaneId;

pub const FLOAT_VISIBLE_PIPE_LINES: usize = 24;
pub const FLOAT_VISIBLE_DICT_LINES: usize = 18;
pub const FLOAT_VISIBLE_FOOTNOTE_LINES: usize = 14;
const EPUB_FOOTNOTE_MAX_CHARS: usize = 1500;

/// Cap for the per-thread EPUB footnote memo.
const EPUB_FOOTNOTE_CACHE_MAX: usize = 64;

thread_local! {
    // Keyed by (path, uri, mtime, len) so a changed EPUB file invalidates entries.
    static EPUB_FOOTNOTE_CACHE: RefCell<HashMap<(PathBuf, String, u128, u64), String>> =
        RefCell::new(HashMap::new());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatTier {
    /// Passive preview while hovering a link or within the grace bridge.
    Hover,
    /// Scoped focus float (receives `j`/`k`/`y`/`RET`; `Esc` unwinds at step 2).
    Focused,
}

/// Behavior class for one selectable quick-settings row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsRowKind {
    Toggle,
    Navigation,
    TtsTransport,
    TtsSpeed,
    TtsVolume,
}

impl SettingsRowKind {
    pub fn is_tts(self) -> bool {
        matches!(self, Self::TtsTransport | Self::TtsSpeed | Self::TtsVolume)
    }
}

/// Quick-settings row so core owns order, labels, values, and dispatch.
#[derive(Debug, Clone)]
pub struct SettingsMenuRow {
    pub action: &'static str,
    pub label: &'static str,
    pub value: String,
    /// Optional subsection header rendered above this row with a 1px divider.
    pub section: Option<&'static str>,
    pub kind: SettingsRowKind,
}

/// Live TTS state embedded in the dedicated quick-settings TTS control block.
#[derive(Debug, Clone)]
pub struct SettingsTtsControls {
    pub state_label: &'static str,
    pub speed: f32,
    pub volume: f32,
    pub model_ready: bool,
}

/// One titled section inside the structured Reading Stats card.
#[derive(Debug, Clone)]
pub struct StatsSection {
    pub title: &'static str,
    pub rows: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub enum FloatPayload {
    PdfLinkPeek {
        buffer_id: BufferId,
        target_page: u32,
        norm_x: f32,
        norm_y: f32,
        zoom_h: f32,
    },
    TextCard {
        title: String,
        lines: Vec<String>,
        full_text: String,
        scroll_line: usize,
        visible_lines: usize,
        jump_target: Option<(u32, f32)>,
        dismiss_on_unhandled: bool,
    },
    SettingsMenu {
        selected: usize,
        rows: Vec<SettingsMenuRow>,
        tts: SettingsTtsControls,
    },
    StatsCard {
        title: String,
        sections: Vec<StatsSection>,
        scroll_line: usize,
        session_active: bool,
        session_paused: bool,
    },
    Dictionary {
        result: LookupResult,
        scroll_line: usize,
        active_entry: usize,
        page_underline_rects: Vec<(u32, [f32; 4])>,
    },
}

impl FloatPayload {
    /// Action dispatched when pressing Enter (`FloatJump`) on a settings menu row.
    pub fn settings_activate_action(&self) -> Option<&'static str> {
        let Self::SettingsMenu { selected, rows, .. } = self else {
            return None;
        };
        let row = rows.get(*selected)?;
        Some(match row.kind {
            SettingsRowKind::Toggle | SettingsRowKind::Navigation => row.action,
            SettingsRowKind::TtsTransport => "tts_toggle",
            SettingsRowKind::TtsSpeed => "tts_speed_up",
            SettingsRowKind::TtsVolume => "tts_volume_up",
        })
    }

    /// Action dispatched when pressing `h`/`l` (`FloatSideStep`) on a settings menu row.
    pub fn settings_side_step_action(&self, delta: i32) -> Option<&'static str> {
        let Self::SettingsMenu { selected, rows, .. } = self else {
            return None;
        };
        let row = rows.get(*selected)?;
        match row.kind {
            SettingsRowKind::Toggle => Some(row.action),
            // Never trigger navigation rows on h/l so the menu stays open.
            SettingsRowKind::Navigation => None,
            SettingsRowKind::TtsTransport => Some(if delta < 0 { "tts_prev" } else { "tts_next" }),
            SettingsRowKind::TtsSpeed => Some(if delta < 0 {
                "tts_speed_down"
            } else {
                "tts_speed_up"
            }),
            SettingsRowKind::TtsVolume => Some(if delta < 0 {
                "tts_volume_down"
            } else {
                "tts_volume_up"
            }),
        }
    }
}

#[derive(Debug, Clone)]
pub enum DictRenderLine {
    EntryHeader {
        entry_idx: usize,
        expression: String,
        reading: String,
        freq_badge: Option<String>,
    },
    Inflection(String),
    DictHeader {
        title: String,
        tags: String,
    },
    Gloss(String),
    Divider,
}

pub fn build_dict_render_lines(
    result: &LookupResult,
    wrap_cols: usize,
) -> (Vec<DictRenderLine>, Vec<usize>) {
    let mut lines = Vec::new();
    let mut entry_starts = Vec::with_capacity(result.entries.len());
    let cols = wrap_cols.max(20);

    for (idx, entry) in result.entries.iter().enumerate() {
        if idx > 0 {
            lines.push(DictRenderLine::Divider);
        }
        entry_starts.push(lines.len());
        lines.push(DictRenderLine::EntryHeader {
            entry_idx: idx,
            expression: entry.expression.clone(),
            reading: entry.reading.clone(),
            freq_badge: entry.freq_badge.clone(),
        });
        if let Some(reason) = &entry.inflection_reason {
            lines.push(DictRenderLine::Inflection(format!("← {reason}")));
        }
        for block in &entry.definitions_by_dict {
            lines.push(DictRenderLine::DictHeader {
                title: block.dict_title.to_uppercase(),
                tags: block.definition_tags.clone(),
            });
            for raw_line in block.glossary_text.lines() {
                let trimmed = raw_line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                for wrapped in wrap_plain_text(trimmed, cols) {
                    lines.push(DictRenderLine::Gloss(wrapped));
                }
            }
        }
    }
    (lines, entry_starts)
}

fn wrap_plain_text(s: &str, max_cols: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_len = 0usize;
    for word in s.split_whitespace() {
        let wlen = word.chars().count();
        if wlen > max_cols {
            // Long word anywhere (line start or mid-line): flush the
            // current line, emit full chunks, keep the tail as `cur`.
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            let mut chunk = String::new();
            let mut chunk_len = 0usize;
            for ch in word.chars() {
                if chunk_len >= max_cols {
                    out.push(std::mem::take(&mut chunk));
                    chunk_len = 0;
                }
                chunk.push(ch);
                chunk_len += 1;
            }
            cur = chunk;
            cur_len = chunk_len;
        } else if cur_len == 0 {
            cur.push_str(word);
            cur_len = wlen;
        } else if cur_len + 1 + wlen <= max_cols {
            cur.push(' ');
            cur.push_str(word);
            cur_len += 1 + wlen;
        } else {
            out.push(std::mem::take(&mut cur));
            cur.push_str(word);
            cur_len = wlen;
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[derive(Debug, Clone)]
pub struct FloatSurfaceState {
    pub pane_id: PaneId,
    pub tier: FloatTier,
    /// `[x, y, w, h]` anchor rect in pane-local coordinates (used for auto-flip).
    pub anchor_pane_rect: [f32; 4],
    pub preferred_w: f32,
    pub preferred_h: f32,
    pub hover_seq: u64,
    pub pointer_over_link: bool,
    pub pointer_over_card: bool,
    pub payload: FloatPayload,
}

impl FloatSurfaceState {
    pub fn dismiss_on_unhandled(&self) -> bool {
        match &self.payload {
            FloatPayload::TextCard {
                dismiss_on_unhandled,
                ..
            } => *dismiss_on_unhandled,
            FloatPayload::Dictionary { .. } => false,
            FloatPayload::PdfLinkPeek { .. }
            | FloatPayload::SettingsMenu { .. }
            | FloatPayload::StatsCard { .. } => true,
        }
    }

    pub fn title(&self) -> String {
        match &self.payload {
            FloatPayload::PdfLinkPeek { target_page, .. } => {
                format!("Link peek · p.{}", target_page + 1)
            }
            FloatPayload::TextCard { title, .. } => title.clone(),
            FloatPayload::SettingsMenu { .. } => "Settings".to_owned(),
            FloatPayload::StatsCard { title, .. } => title.clone(),
            FloatPayload::Dictionary { result, .. } => result
                .entries
                .first()
                .map(|e| e.matched_surface.clone())
                .unwrap_or_else(|| "Dictionary".to_owned()),
        }
    }

    pub fn scroll_by(&mut self, delta: isize, wrap_cols: usize) {
        match &mut self.payload {
            FloatPayload::TextCard {
                lines,
                scroll_line,
                visible_lines,
                ..
            } => {
                let max_scroll = lines.len().saturating_sub(*visible_lines);
                let next = (*scroll_line as isize + delta).clamp(0, max_scroll as isize) as usize;
                *scroll_line = next;
            }
            FloatPayload::SettingsMenu { selected, rows, .. } => {
                let max = rows.len().saturating_sub(1) as isize;
                *selected = (*selected as isize + delta).clamp(0, max) as usize;
            }
            FloatPayload::StatsCard {
                sections,
                scroll_line,
                ..
            } => {
                let total_lines: usize = sections.iter().map(|s| 1 + s.rows.len()).sum();
                let max_scroll = total_lines.saturating_sub(12);
                *scroll_line =
                    (*scroll_line as isize + delta).clamp(0, max_scroll as isize) as usize;
            }
            FloatPayload::Dictionary {
                result,
                scroll_line,
                active_entry,
                ..
            } => {
                let (lines, starts) = build_dict_render_lines(result, wrap_cols);
                let max_scroll = lines.len().saturating_sub(FLOAT_VISIBLE_DICT_LINES);
                let next = (*scroll_line as isize + delta).clamp(0, max_scroll as isize) as usize;
                *scroll_line = next;
                if let Some(pos) = starts.iter().rposition(|&s| s <= next) {
                    *active_entry = pos;
                }
            }
            FloatPayload::PdfLinkPeek { .. } => {}
        }
    }

    pub fn step_entry(&mut self, delta: isize, wrap_cols: usize) {
        if matches!(self.payload, FloatPayload::SettingsMenu { .. }) {
            // Menu rows step exactly like scrolling (clamped selection).
            self.scroll_by(delta, wrap_cols);
            return;
        }
        if let FloatPayload::Dictionary {
            result,
            scroll_line,
            active_entry,
            ..
        } = &mut self.payload
        {
            if result.entries.is_empty() {
                return;
            }
            let (lines, starts) = build_dict_render_lines(result, wrap_cols);
            let next_idx = (*active_entry as isize + delta)
                .clamp(0, result.entries.len() as isize - 1) as usize;
            *active_entry = next_idx;
            let max_scroll = lines.len().saturating_sub(FLOAT_VISIBLE_DICT_LINES);
            *scroll_line = starts.get(next_idx).copied().unwrap_or(0).min(max_scroll);
        }
    }

    pub fn yank_text(&self) -> Option<String> {
        match &self.payload {
            FloatPayload::TextCard { full_text, .. } => Some(full_text.clone()),
            FloatPayload::Dictionary {
                result,
                active_entry,
                ..
            } => {
                let entry = result
                    .entries
                    .get(*active_entry)
                    .or_else(|| result.entries.first())?;
                let first_gloss = entry
                    .definitions_by_dict
                    .first()
                    .and_then(|d| {
                        d.glossary_text
                            .lines()
                            .map(str::trim)
                            .find(|l| !l.is_empty())
                    })
                    .unwrap_or("");
                if first_gloss.is_empty() {
                    Some(entry.expression.clone())
                } else {
                    Some(format!("{} — {}", entry.expression, first_gloss))
                }
            }
            FloatPayload::PdfLinkPeek { .. }
            | FloatPayload::SettingsMenu { .. }
            | FloatPayload::StatsCard { .. } => None,
        }
    }

    pub fn jump_target(&self) -> Option<(u32, f32)> {
        match &self.payload {
            FloatPayload::PdfLinkPeek {
                target_page,
                norm_y,
                ..
            } => Some((*target_page, *norm_y)),
            FloatPayload::TextCard { jump_target, .. } => *jump_target,
            FloatPayload::Dictionary { .. }
            | FloatPayload::SettingsMenu { .. }
            | FloatPayload::StatsCard { .. } => None,
        }
    }

    /// Auto-flip inside the 8px pane margins so the card never crosses edges or chrome.
    pub fn compute_rect_in_pane(&self, pane_w: f32, pane_h: f32) -> [f32; 4] {
        let margin = 8.0_f32;
        let max_w = (pane_w - margin * 2.0).max(120.0);
        let max_h = (pane_h - margin * 2.0).max(96.0);
        let w = self.preferred_w.min(max_w);
        let h = self.preferred_h.min(max_h);

        let [ax, ay, aw, ah] = self.anchor_pane_rect;
        let gap = 6.0_f32;

        // Horizontal: align with the anchor, flipping inside the pane.
        let mut x = ax;
        if x + w > pane_w - margin {
            x = (ax + aw - w).max(margin);
        }
        x = x.clamp(margin, (pane_w - margin - w).max(margin));

        // Vertical: prefer below the anchor, flip above when it overflows.
        let below_y = ay + ah + gap;
        let above_y = ay - gap - h;
        let y = if below_y + h <= pane_h - margin {
            below_y
        } else if above_y >= margin {
            above_y
        } else {
            (pane_h - margin - h).max(margin)
        };

        [x, y, w, h]
    }
}

/// Extract plain text from an EPUB XHTML `#fragment_id` container, capped at `1500` chars.
pub fn extract_epub_footnote(epub_path: &Path, raw_uri: &str) -> Option<String> {
    let (file_part, frag_raw) = raw_uri.split_once('#')?;
    let frag_id = percent_decode_simple(frag_raw.trim());
    if frag_id.is_empty() {
        return None;
    }

    let (mtime_nanos, file_len) = std::fs::metadata(epub_path)
        .map(|m| {
            (
                m.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0),
                m.len(),
            )
        })
        .unwrap_or((0, 0));
    let cache_key = (
        epub_path.to_path_buf(),
        raw_uri.to_owned(),
        mtime_nanos,
        file_len,
    );
    if let Some(cached) = EPUB_FOOTNOTE_CACHE.with(|cache| cache.borrow().get(&cache_key).cloned())
    {
        tracing::trace!(path = %epub_path.display(), uri = raw_uri, "EPUB footnote cache hit");
        return Some(cached);
    }
    tracing::trace!(path = %epub_path.display(), uri = raw_uri, "EPUB footnote cache miss");

    let file = match std::fs::File::open(epub_path) {
        Ok(f) => f,
        Err(err) => {
            tracing::debug!(path = %epub_path.display(), %err, "failed to open EPUB for footnote extraction");
            return None;
        }
    };
    let mut archive = match ZipArchive::new(file) {
        Ok(a) => a,
        Err(err) => {
            tracing::debug!(path = %epub_path.display(), %err, "failed to read EPUB zip archive for footnote");
            return None;
        }
    };

    let raw_target = percent_decode_simple(file_part.trim());
    let clean_target: String = raw_target
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .collect::<Vec<_>>()
        .join("/");

    let candidate_entries: Vec<String> = if clean_target.is_empty() {
        archive
            .file_names()
            .filter_map(|r| r.ok().map(|s| s.into_owned()))
            .filter(|n| n.ends_with(".xhtml") || n.ends_with(".html"))
            .collect()
    } else {
        vec![resolve_epub_entry_name(&mut archive, &clean_target)?]
    };

    const MAX_FOOTNOTE_XHTML_BYTES: u64 = 2 * 1024 * 1024;
    let mut normalized = String::new();
    for entry_name in candidate_entries {
        let mut xml_bytes = String::new();
        let Ok(entry) = archive.by_name(&entry_name) else {
            continue;
        };
        if entry
            .take(MAX_FOOTNOTE_XHTML_BYTES)
            .read_to_string(&mut xml_bytes)
            .is_err()
        {
            continue;
        }
        if !xml_bytes.contains(frag_id.as_str()) {
            continue;
        }
        let Ok(document) = roxmltree::Document::parse(&xml_bytes) else {
            continue;
        };
        let Some(target_node) = document
            .descendants()
            .find(|n| n.attribute("id") == Some(frag_id.as_str()))
        else {
            continue;
        };
        let container = find_footnote_container(target_node);
        let mut raw_text = String::new();
        collect_node_text(container, &mut raw_text);
        normalized = collapse_footnote_whitespace(&raw_text);
        if !normalized.is_empty() {
            break;
        }
    }
    if normalized.is_empty() {
        return None;
    }

    let result = if normalized.chars().count() > EPUB_FOOTNOTE_MAX_CHARS {
        let head: String = normalized
            .chars()
            .take(EPUB_FOOTNOTE_MAX_CHARS - 1)
            .collect();
        format!("{}…", head.trim_end())
    } else {
        normalized
    };

    EPUB_FOOTNOTE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= EPUB_FOOTNOTE_CACHE_MAX {
            tracing::debug!(evicted = cache.len(), "EPUB footnote cache full; clearing");
            cache.clear();
        }
        cache.insert(cache_key, result.clone());
    });
    Some(result)
}

fn resolve_epub_entry_name<R: std::io::Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    target: &str,
) -> Option<String> {
    // Exact lookup avoids collecting all entry names per hover; scan only for suffix/empty targets.
    if !target.is_empty() && archive.by_name(target).is_ok() {
        return Some(target.to_owned());
    }
    let names: Vec<String> = archive
        .file_names()
        .filter_map(|r| r.ok().map(|s| s.into_owned()))
        .collect();
    if target.is_empty() {
        return names
            .into_iter()
            .find(|n| n.ends_with(".xhtml") || n.ends_with(".html"));
    }
    if let Some(exact) = names.iter().find(|n| n.as_str() == target) {
        return Some(exact.clone());
    }
    let suffix = format!("/{target}");
    names
        .iter()
        .find(|n| n.ends_with(&suffix))
        .or_else(|| names.iter().find(|n| n.ends_with(target)))
        .cloned()
}

fn find_footnote_container<'a>(node: roxmltree::Node<'a, 'a>) -> roxmltree::Node<'a, 'a> {
    let is_block = |n: roxmltree::Node<'a, 'a>| {
        matches!(
            n.tag_name().name().to_ascii_lowercase().as_str(),
            "aside" | "li" | "dd" | "div" | "p" | "blockquote" | "section"
        )
    };
    if is_block(node) {
        return node;
    }
    for anc in node.ancestors() {
        if is_block(anc) {
            return anc;
        }
    }
    node
}

fn collect_node_text(root: roxmltree::Node<'_, '_>, out: &mut String) {
    const MAX_FOOTNOTE_XML_NODES: usize = 64_000;
    enum Step<'a, 'd> {
        Enter(roxmltree::Node<'a, 'd>),
        EndBlock,
    }
    let mut stack = vec![Step::Enter(root)];
    let mut visits = 0usize;

    while let Some(step) = stack.pop() {
        match step {
            Step::EndBlock => {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            Step::Enter(node) => {
                visits += 1;
                if visits > MAX_FOOTNOTE_XML_NODES {
                    tracing::warn!(
                        max_nodes = MAX_FOOTNOTE_XML_NODES,
                        "EPUB footnote XML node limit reached; truncating text"
                    );
                    break;
                }
                if node.is_text() {
                    if let Some(t) = node.text() {
                        out.push_str(t);
                    }
                    continue;
                }
                let tag = node.tag_name().name().to_ascii_lowercase();
                if matches!(tag.as_str(), "script" | "style") {
                    continue;
                }
                let is_block_sep = matches!(
                    tag.as_str(),
                    "p" | "br"
                        | "li"
                        | "div"
                        | "aside"
                        | "dd"
                        | "blockquote"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                );
                if is_block_sep {
                    stack.push(Step::EndBlock);
                }
                let children: Vec<_> = node.children().collect();
                for child in children.into_iter().rev() {
                    stack.push(Step::Enter(child));
                }
            }
        }
    }
}

fn collapse_footnote_whitespace(raw: &str) -> String {
    raw.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn percent_decode_simple(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn write_test_epub(path: &Path, entry_name: &str, body: &str) {
        let file = std::fs::File::create(path).unwrap();
        let mut zw = ZipWriter::new(file);
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let deflated = SimpleFileOptions::default();
        zw.start_file("mimetype", stored).unwrap();
        zw.write_all(b"application/epub+zip").unwrap();
        zw.start_file(entry_name, deflated).unwrap();
        zw.write_all(body.as_bytes()).unwrap();
        zw.finish().unwrap();
    }

    #[test]
    fn extract_epub_footnote_reads_anchor_container_and_collapses_whitespace() {
        let dir = tempfile::tempdir().unwrap();
        let epub = dir.path().join("notes.epub");
        let xhtml = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
  <body>
    <aside id="fn1">
      <p>First   line of   the footnote.</p>
      <p>Second line.<script>ignored()</script></p>
    </aside>
  </body>
</html>"#;
        write_test_epub(&epub, "OEBPS/notes.xhtml", xhtml);

        let text = extract_epub_footnote(&epub, "notes.xhtml#fn1").expect("expected footnote text");
        assert_eq!(text, "First line of the footnote.\nSecond line.");

        // Empty file part falls back to the first XHTML entry.
        let via_frag_only = extract_epub_footnote(&epub, "#fn1").unwrap();
        assert_eq!(via_frag_only, text);
    }

    #[test]
    fn extract_epub_footnote_returns_none_for_missing_fragment_malformed_xml_and_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let valid_epub = dir.path().join("valid.epub");
        write_test_epub(
            &valid_epub,
            "OEBPS/ch1.xhtml",
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p id="a">Hello</p></body></html>"#,
        );

        assert!(extract_epub_footnote(&valid_epub, "ch1.xhtml").is_none());
        assert!(extract_epub_footnote(&valid_epub, "ch1.xhtml#").is_none());
        assert!(extract_epub_footnote(&valid_epub, "ch1.xhtml#missing").is_none());

        let bad_xml_epub = dir.path().join("bad.epub");
        write_test_epub(
            &bad_xml_epub,
            "OEBPS/ch1.xhtml",
            "<html id='fn1'><p>unclosed",
        );
        assert!(extract_epub_footnote(&bad_xml_epub, "ch1.xhtml#fn1").is_none());

        let missing = dir.path().join("does-not-exist.epub");
        assert!(extract_epub_footnote(&missing, "ch1.xhtml#fn1").is_none());
    }
}
