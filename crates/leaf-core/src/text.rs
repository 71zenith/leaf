use std::path::Path;

use mupdf::text_page::{TextBlockContent, TextPageFlags};
use mupdf::{Document, Rect};

use crate::buffer::{DocFormat, open_doc_with_epub_cfg};
use crate::config::EpubConfig;
use crate::error::Result;

#[derive(Debug, Clone)]
pub struct TextCharBox {
    pub ch: char,
    pub rect_norm: [f32; 4],
    pub block_idx: usize,
    pub line_idx: usize,
}

#[derive(Debug, Clone, Default)]
pub struct PageTextData {
    pub chars: Vec<TextCharBox>,
}

/// Extract structured normalized characters from a page via MuPDF `fz_stext_page`.
pub fn extract_page_text_from_doc(doc: &Document, mupdf_page_idx: usize) -> Result<PageTextData> {
    let page = doc.load_page(mupdf_page_idx as i32)?;
    let bounds = page.bounds()?;
    let bw = bounds.width().max(1.0);
    let bh = bounds.height().max(1.0);

    let tp = page.to_text_page(TextPageFlags::PRESERVE_WHITESPACE | TextPageFlags::ACCURATE_BBOXES)?;
    let structured = tp.structured();

    let mut chars = Vec::new();
    for (block_idx, block) in structured.blocks.into_iter().enumerate() {
        let TextBlockContent::Text { lines } = block.content else {
            continue;
        };
        for (line_idx, line) in lines.into_iter().enumerate() {
            for st_char in line.chars {
                let rect = Rect::from(st_char.quad);
                let x0 = ((rect.x0 - bounds.x0) / bw).clamp(0.0, 1.0);
                let y0 = ((rect.y0 - bounds.y0) / bh).clamp(0.0, 1.0);
                let x1 = ((rect.x1 - bounds.x0) / bw).clamp(x0, 1.0);
                let y1 = ((rect.y1 - bounds.y0) / bh).clamp(y0, 1.0);
                chars.push(TextCharBox {
                    ch: st_char.ch,
                    rect_norm: [x0, y0, x1, y1],
                    block_idx,
                    line_idx,
                });
            }
        }
    }

    Ok(PageTextData { chars })
}

pub fn extract_page_text(
    path: &Path,
    format: DocFormat,
    epub_cfg: &EpubConfig,
    mupdf_page_idx: usize,
) -> Result<PageTextData> {
    let doc = open_doc_with_epub_cfg(path, format, epub_cfg)?;
    extract_page_text_from_doc(&doc, mupdf_page_idx)
}

/// Merge contiguous characters sharing a visual line `(block_idx, line_idx)` into
/// single line-union `[x0, y0, x1, y1]` rectangles (`zathura-pdf-mupdf` style).
pub fn merge_line_union_rects<'a>(
    chars: impl IntoIterator<Item = &'a TextCharBox>,
) -> Vec<[f32; 4]> {
    let mut rects: Vec<[f32; 4]> = Vec::new();
    let mut cur_key: Option<(usize, usize)> = None;
    let mut cur_rect: Option<[f32; 4]> = None;

    for ch in chars {
        let r = ch.rect_norm;
        if r[2] <= r[0] && r[3] <= r[1] {
            continue;
        }
        let key = (ch.block_idx, ch.line_idx);
        match (cur_key, cur_rect) {
            (Some(k), Some(prev)) if k == key => {
                cur_rect = Some([
                    prev[0].min(r[0]),
                    prev[1].min(r[1]),
                    prev[2].max(r[2]),
                    prev[3].max(r[3]),
                ]);
            }
            (_, Some(prev)) => {
                rects.push(prev);
                cur_key = Some(key);
                cur_rect = Some(r);
            }
            (_, None) => {
                cur_key = Some(key);
                cur_rect = Some(r);
            }
        }
    }
    if let Some(prev) = cur_rect {
        rects.push(prev);
    }
    rects
}

pub fn expand_ligature(ch: char) -> Option<&'static str> {
    match ch {
        '\u{FB00}' => Some("ff"),
        '\u{FB01}' => Some("fi"),
        '\u{FB02}' => Some("fl"),
        '\u{FB03}' => Some("ffi"),
        '\u{FB04}' => Some("ffl"),
        '\u{FB05}' | '\u{FB06}' => Some("st"),
        _ => None,
    }
}

pub fn push_expanded_char(out: &mut String, ch: char, lowercase: bool) {
    if let Some(rep) = expand_ligature(ch) {
        out.push_str(rep);
    } else if lowercase {
        for lc in ch.to_lowercase() {
            out.push(lc);
        }
    } else {
        out.push(ch);
    }
}

/// Normalize selected `TextCharBox` slice:
/// - expands typographic ligatures (`ﬁ` -> `fi`, etc.),
/// - de-hyphenates soft line-wrap hyphens across lines within the same block,
/// - preserves paragraph breaks (`\n\n`) on block transitions.
pub fn normalize_selected_text(chars: &[TextCharBox]) -> String {
    if chars.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(chars.len());
    let mut prev_block = chars[0].block_idx;
    let mut prev_line = chars[0].line_idx;

    for (idx, box_ch) in chars.iter().enumerate() {
        let ch = box_ch.ch;
        if box_ch.block_idx != prev_block {
            while out.ends_with(' ') {
                out.pop();
            }
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            prev_block = box_ch.block_idx;
            prev_line = box_ch.line_idx;
        } else if box_ch.line_idx != prev_line {
            let trimmed_end = out.trim_end_matches(' ');
            let next_non_ws = chars[idx..]
                .iter()
                .find(|c| c.block_idx == box_ch.block_idx && !c.ch.is_whitespace())
                .map(|c| c.ch);
            let is_soft_hyphen = (trimmed_end.ends_with('-') || trimmed_end.ends_with('\u{00AD}'))
                && next_non_ws.is_some_and(|c| c.is_lowercase());

            if is_soft_hyphen {
                while out.ends_with(' ') {
                    out.pop();
                }
                if out.ends_with('-') || out.ends_with('\u{00AD}') {
                    out.pop();
                }
            } else {
                while out.ends_with(' ') {
                    out.pop();
                }
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push(' ');
                }
            }
            prev_line = box_ch.line_idx;
        }

        if ch == '\u{00A0}' {
            out.push(' ');
        } else {
            push_expanded_char(&mut out, ch, false);
        }
    }

    out.trim().to_owned()
}
