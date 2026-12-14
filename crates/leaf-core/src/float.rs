use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use zip::ZipArchive;

use crate::analytics::AnalyticsSnapshot;
use crate::buffer::BufferId;
use crate::dict::LookupResult;
use crate::pane::PaneId;

pub const FLOAT_VISIBLE_PIPE_LINES: usize = 24;
pub const FLOAT_VISIBLE_DICT_LINES: usize = 18;
pub const EPUB_FOOTNOTE_MAX_CHARS: usize = 1500;

/// Cap for the per-thread EPUB footnote memo (Q16).
const EPUB_FOOTNOTE_CACHE_MAX: usize = 64;

thread_local! {
    // `(epub path, raw uri incl. file + fragment, mtime_nanos, len)` ->
    // extracted plain text. The metadata in the key invalidates entries
    // when the EPUB file is replaced on disk (one stat per hover, far
    // cheaper than re-opening/re-parsing the zip).
    static EPUB_FOOTNOTE_CACHE: RefCell<HashMap<(PathBuf, String, u128, u64), String>> =
        RefCell::new(HashMap::new());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatTier {
    /// Tier 1 passive preview while hovering a link or within the 250ms grace bridge.
    Tier1Hover,
    /// Tier 3 scoped focus float (receives `j`/`k`/`y`/`RET`; `Esc` unwinds at step 2).
    Tier3Focused,
}

#[derive(Debug, Clone)]
pub enum FloatPayload {
    PdfLinkPeek {
        buffer_id: BufferId,
        target_page: u32,
        norm_x: f32,
        norm_y: f32,
    },
    EpubFootnote {
        title: String,
        plain_text: String,
        target_page: u32,
        norm_y: f32,
        scroll_line: usize,
    },
    PipeOutput {
        title: String,
        source_page: u32,
        lines: Vec<String>,
        scroll_line: usize,
        full_text: String,
    },
    Analytics {
        snapshot: AnalyticsSnapshot,
        selected_idx: usize,
    },
    Dictionary {
        result: LookupResult,
        scroll_line: usize,
        active_entry: usize,
        page_underline_rects: Vec<(u32, [f32; 4])>,
    },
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
        if cur_len == 0 {
            if wlen > max_cols {
                let mut chunk = String::new();
                for ch in word.chars() {
                    if chunk.chars().count() >= max_cols {
                        out.push(std::mem::take(&mut chunk));
                    }
                    chunk.push(ch);
                }
                cur = chunk;
                cur_len = cur.chars().count();
            } else {
                cur.push_str(word);
                cur_len = wlen;
            }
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
        !matches!(
            self.payload,
            FloatPayload::PipeOutput { .. }
                | FloatPayload::Analytics { .. }
                | FloatPayload::Dictionary { .. }
        )
    }

    pub fn title(&self) -> String {
        match &self.payload {
            FloatPayload::PdfLinkPeek { target_page, .. } => {
                format!("Link peek · p.{}", target_page + 1)
            }
            FloatPayload::EpubFootnote { title, .. } => title.clone(),
            FloatPayload::PipeOutput { title, .. } => title.clone(),
            FloatPayload::Analytics { .. } => "Reading Analytics".to_owned(),
            FloatPayload::Dictionary { result, .. } => result
                .entries
                .first()
                .map(|e| e.matched_surface.clone())
                .unwrap_or_else(|| "Dictionary".to_owned()),
        }
    }

    pub fn footer_text(&self) -> String {
        match &self.payload {
            FloatPayload::PdfLinkPeek { target_page, .. } => {
                format!("p.{}  ·  RET jump  ·  Esc close", target_page + 1)
            }
            FloatPayload::EpubFootnote { target_page, .. } => {
                format!(
                    "p.{}  ·  y yank  ·  RET jump  ·  Esc close",
                    target_page + 1
                )
            }
            FloatPayload::PipeOutput {
                source_page,
                lines,
                scroll_line,
                ..
            } => {
                let total = lines.len().max(1);
                let start = (scroll_line + 1).min(total);
                let end = (scroll_line + FLOAT_VISIBLE_PIPE_LINES).min(total);
                format!(
                    "{start}–{end} / {}  ·  From p.{}  ·  y yank  ·  Esc close",
                    lines.len(),
                    source_page + 1
                )
            }
            FloatPayload::Analytics { .. } => "j/k select · Enter jump · Esc close".to_owned(),
            FloatPayload::Dictionary { .. } => {
                "j/k scroll · n/p entry · y yank · Esc close".to_owned()
            }
        }
    }

    pub fn scroll_by(&mut self, delta: isize) {
        match &mut self.payload {
            FloatPayload::PipeOutput {
                lines, scroll_line, ..
            } => {
                let max_scroll = lines.len().saturating_sub(FLOAT_VISIBLE_PIPE_LINES);
                let next = (*scroll_line as isize + delta).clamp(0, max_scroll as isize) as usize;
                *scroll_line = next;
            }
            FloatPayload::EpubFootnote {
                plain_text,
                scroll_line,
                ..
            } => {
                let total = plain_text.lines().count();
                let max_scroll = total.saturating_sub(14);
                let next = (*scroll_line as isize + delta).clamp(0, max_scroll as isize) as usize;
                *scroll_line = next;
            }
            FloatPayload::Analytics {
                snapshot,
                selected_idx,
            } => {
                let len = snapshot
                    .active_book
                    .as_ref()
                    .map(|b| b.high_dwell_pages.len())
                    .unwrap_or(0);
                if len > 0 {
                    let next = (*selected_idx as isize + delta).clamp(0, len as isize - 1) as usize;
                    *selected_idx = next;
                }
            }
            FloatPayload::Dictionary {
                result,
                scroll_line,
                active_entry,
                ..
            } => {
                let (lines, starts) = build_dict_render_lines(result, 50);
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

    pub fn step_entry(&mut self, delta: isize) {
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
            let (lines, starts) = build_dict_render_lines(result, 50);
            let next_idx = (*active_entry as isize + delta)
                .clamp(0, result.entries.len() as isize - 1) as usize;
            *active_entry = next_idx;
            let max_scroll = lines.len().saturating_sub(FLOAT_VISIBLE_DICT_LINES);
            *scroll_line = starts.get(next_idx).copied().unwrap_or(0).min(max_scroll);
        }
    }

    pub fn yank_text(&self) -> Option<String> {
        match &self.payload {
            FloatPayload::EpubFootnote { plain_text, .. } => Some(plain_text.clone()),
            FloatPayload::PipeOutput { full_text, .. } => Some(full_text.clone()),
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
            FloatPayload::PdfLinkPeek { .. } | FloatPayload::Analytics { .. } => None,
        }
    }

    pub fn jump_target(&self) -> Option<(u32, f32)> {
        match &self.payload {
            FloatPayload::PdfLinkPeek {
                target_page,
                norm_y,
                ..
            }
            | FloatPayload::EpubFootnote {
                target_page,
                norm_y,
                ..
            } => Some((*target_page, *norm_y)),
            FloatPayload::Analytics {
                snapshot,
                selected_idx,
            } => snapshot
                .active_book
                .as_ref()
                .and_then(|b| b.high_dwell_pages.get(*selected_idx))
                .map(|p| (p.page_idx, 0.0)),
            FloatPayload::PipeOutput { .. } | FloatPayload::Dictionary { .. } => None,
        }
    }

    /// Auto-flip floating card cleanly inside `[8..pane_w-8, 8..pane_h-8]` so it
    /// never crosses pane edges or overlaps header/statusline chrome.
    pub fn compute_rect_in_pane(&self, pane_w: f32, pane_h: f32) -> [f32; 4] {
        let margin = 8.0_f32;
        let max_w = (pane_w - margin * 2.0).max(120.0);
        let max_h = (pane_h - margin * 2.0).max(96.0);
        let w = self.preferred_w.min(max_w);
        let h = self.preferred_h.min(max_h);

        if matches!(self.payload, FloatPayload::Analytics { .. }) {
            let x = ((pane_w - w) * 0.5).max(margin);
            let y = ((pane_h - h) * 0.35).max(margin);
            return [x, y, w, h];
        }

        let [ax, ay, aw, ah] = self.anchor_pane_rect;
        let gap = 6.0_f32;

        // Horizontal: align with anchor left edge, clamped/flipped inside pane.
        let mut x = ax;
        if x + w > pane_w - margin {
            x = (ax + aw - w).max(margin);
        }
        x = x.clamp(margin, (pane_w - margin - w).max(margin));

        // Vertical: prefer below anchor; auto-flip above anchor if bottom overflows.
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

/// Extract clean plain text from an EPUB XHTML `#fragment_id` container (`aside`,
/// `li`, `dd`, `p`, `div`) using `roxmltree`, capped cleanly at `1500` chars.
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
        return Some(cached);
    }

    let file = std::fs::File::open(epub_path).ok()?;
    let mut archive = ZipArchive::new(file).ok()?;

    let clean_target = percent_decode_simple(file_part.trim().trim_start_matches("./"));
    let entry_name = resolve_epub_entry_name(&mut archive, &clean_target)?;

    let mut xml_bytes = String::new();
    const MAX_FOOTNOTE_XHTML_BYTES: u64 = 2 * 1024 * 1024;
    let entry = archive.by_name(&entry_name).ok()?;
    entry
        .take(MAX_FOOTNOTE_XHTML_BYTES)
        .read_to_string(&mut xml_bytes)
        .ok()?;

    let doc = roxmltree::Document::parse(&xml_bytes).ok()?;
    let target_node = doc
        .descendants()
        .find(|n| n.attribute("id") == Some(frag_id.as_str()))?;

    let container = find_footnote_container(target_node);
    let mut raw_text = String::new();
    collect_node_text(container, &mut raw_text);
    let normalized = collapse_footnote_whitespace(&raw_text);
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
    // Fast path: exact zip entry lookup by name (Q16), avoiding collecting
    // every entry name in the archive on each hover. Fall back to the scan
    // below when the target needs suffix/empty-target resolution.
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
        .find(|n| n.ends_with(&suffix) || n.ends_with(target))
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
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
