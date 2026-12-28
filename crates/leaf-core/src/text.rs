use mupdf::text_page::{TextBlockContent, TextPageFlags};
use mupdf::{Document, Rect};

use crate::error::Result;

#[derive(Debug, Clone)]
pub struct TextCharBox {
    pub ch: char,
    pub rect_norm: [f32; 4],
    pub block_idx: u32,
    pub line_idx: u32,
}

#[derive(Debug, Clone, Default)]
pub struct PageTextData {
    pub chars: Vec<TextCharBox>,
}

/// Extract normalized page-space image rects via a native-device probe, deduped.
/// Images under `min_size_pt` on both axes are skipped (the hint-label threshold).
pub fn extract_page_images_from_doc(
    document: &Document,
    mupdf_page_idx: usize,
    min_size_pt: f32,
) -> Result<Vec<[f32; 4]>> {
    use std::cell::RefCell;
    use std::rc::Rc;
    #[derive(Default)]
    struct ImageProbeDevice {
        rects: Vec<mupdf::Rect>,
    }
    impl mupdf::NativeDevice for ImageProbeDevice {
        fn fill_image(
            &mut self,
            _img: &mupdf::Image,
            cmt: mupdf::Matrix,
            alpha: f32,
            _cp: mupdf::ColorParams,
        ) {
            if alpha <= 0.0 {
                return;
            }
            self.rects
                .push(mupdf::Rect::new(0.0, 0.0, 1.0, 1.0).transform(&cmt));
        }
        // Intentionally ignore `fill_image_mask`: 1-bit stencil masks are scanned text
        // or Type 3 bitmap glyphs, not photographs, and must invert in Dark/Sepia mode.
    }
    let page = document.load_page(mupdf_page_idx as i32)?;
    let bounds = page.bounds()?;
    let bw = bounds.width().max(1.0);
    let bh = bounds.height().max(1.0);
    if !bounds.x0.is_finite() || !bounds.y0.is_finite() || !bw.is_finite() || !bh.is_finite() {
        tracing::warn!(
            mupdf_page = mupdf_page_idx,
            ?bounds,
            "skipping image extraction for non-finite page bounds"
        );
        return Ok(Vec::new());
    }
    let probe = Rc::new(RefCell::new(ImageProbeDevice::default()));
    let dev = mupdf::Device::from_native(probe.clone())?;
    if let Err(err) = page.run(&dev, &mupdf::Matrix::IDENTITY) {
        tracing::debug!(mupdf_page = mupdf_page_idx, %err, "image probe page.run failed");
    }
    drop(dev);
    let mut out: Vec<[f32; 4]> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for r in probe.borrow().rects.iter() {
        if !r.x0.is_finite() || !r.y0.is_finite() || !r.x1.is_finite() || !r.y1.is_finite() {
            continue;
        }
        if (r.x1 - r.x0).abs() < min_size_pt && (r.y1 - r.y0).abs() < min_size_pt {
            continue;
        }
        let norm = [
            ((r.x0 - bounds.x0) / bw).clamp(0.0, 1.0),
            ((r.y0 - bounds.y0) / bh).clamp(0.0, 1.0),
            ((r.x1 - bounds.x0) / bw).clamp(0.0, 1.0),
            ((r.y1 - bounds.y0) / bh).clamp(0.0, 1.0),
        ];
        if norm[2] <= norm[0] || norm[3] <= norm[1] {
            continue;
        }
        let key = (
            (norm[0] * 1000.0) as i32,
            (norm[1] * 1000.0) as i32,
            (norm[2] * 1000.0) as i32,
            (norm[3] * 1000.0) as i32,
        );
        if seen.insert(key) {
            out.push(norm);
        }
    }
    tracing::trace!(
        mupdf_page = mupdf_page_idx,
        probed = probe.borrow().rects.len(),
        kept = out.len(),
        "extracted page image rects"
    );
    Ok(out)
}

/// Extract structured normalized characters from a page via MuPDF `fz_stext_page`.
pub fn extract_page_text_from_doc(
    document: &Document,
    mupdf_page_idx: usize,
) -> Result<PageTextData> {
    let page = document.load_page(mupdf_page_idx as i32)?;
    let bounds = page.bounds()?;
    let bw = bounds.width().max(1.0);
    let bh = bounds.height().max(1.0);
    if !bounds.x0.is_finite() || !bounds.y0.is_finite() || !bw.is_finite() || !bh.is_finite() {
        tracing::warn!(
            mupdf_page = mupdf_page_idx,
            ?bounds,
            "skipping text extraction for non-finite page bounds"
        );
        return Ok(PageTextData { chars: Vec::new() });
    }

    let text_page =
        page.to_text_page(TextPageFlags::PRESERVE_WHITESPACE | TextPageFlags::ACCURATE_BBOXES)?;
    let structured = text_page.structured();

    let mut chars = Vec::new();
    for (block_idx, block) in structured.blocks.into_iter().enumerate() {
        let TextBlockContent::Text { lines } = block.content else {
            continue;
        };
        for (line_idx, line) in lines.into_iter().enumerate() {
            for structured_char in line.chars {
                let rect = Rect::from(structured_char.quad);
                if !rect.x0.is_finite()
                    || !rect.y0.is_finite()
                    || !rect.x1.is_finite()
                    || !rect.y1.is_finite()
                {
                    continue;
                }
                let x0 = ((rect.x0 - bounds.x0) / bw).clamp(0.0, 1.0);
                let y0 = ((rect.y0 - bounds.y0) / bh).clamp(0.0, 1.0);
                let x1 = ((rect.x1 - bounds.x0) / bw).clamp(x0, 1.0);
                let y1 = ((rect.y1 - bounds.y0) / bh).clamp(y0, 1.0);
                push_char_boxes(
                    &mut chars,
                    structured_char.ch,
                    [x0, y0, x1, y1],
                    block_idx as u32,
                    line_idx as u32,
                );
            }
        }
    }

    tracing::trace!(
        mupdf_page = mupdf_page_idx,
        chars = chars.len(),
        "extracted page text"
    );
    Ok(PageTextData { chars })
}

/// Merge contiguous characters sharing a visual line `(block_idx, line_idx)` into
/// single line-union `[x0, y0, x1, y1]` rectangles (`zathura-pdf-mupdf` style).
pub fn merge_line_union_rects<'a>(
    chars: impl IntoIterator<Item = &'a TextCharBox>,
) -> Vec<[f32; 4]> {
    let mut rects: Vec<[f32; 4]> = Vec::new();
    let mut cur_key: Option<(u32, u32)> = None;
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

/// True for CJK ideographs and kana where wrapped lines join without spaces.
pub(crate) fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{3040}'..='\u{309F}'
            | '\u{30A0}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
    )
}

/// True when `s` ends with a soft line-break hyphen (`-`, U+00AD, U+2010), the
/// join point for de-hyphenation in selection text and search haystacks.
pub(crate) fn ends_with_soft_hyphen(s: &str) -> bool {
    s.chars()
        .last()
        .is_some_and(|c| matches!(c, '-' | '\u{00AD}' | '\u{2010}'))
}

/// Whether a soft-hyphen join applies: trailing soft hyphen plus a
/// non-whitespace continuation on the next line.
pub(crate) fn is_soft_hyphen_join(trimmed_end: &str, next_non_ws: Option<char>) -> bool {
    ends_with_soft_hyphen(trimmed_end) && next_non_ws.is_some()
}

/// Keep the hyphen before an uppercase continuation (`New-York`) but drop it
/// before lowercase (`hyphen`) and always for U+00AD.
pub(crate) fn keep_soft_hyphen(trimmed_end: &str, next_non_ws: Option<char>) -> bool {
    next_non_ws.is_some_and(|c| !c.is_lowercase()) && !trimmed_end.ends_with('\u{00AD}')
}

/// Strip trailing soft hyphens (cross-page search boundary variant).
pub(crate) fn trim_soft_hyphens(s: &str) -> &str {
    s.trim_end_matches(['-', '\u{00AD}', '\u{2010}'])
}

fn push_char_boxes(
    out: &mut Vec<TextCharBox>,
    ch: char,
    rect_norm: [f32; 4],
    block_idx: u32,
    line_idx: u32,
) {
    // Expand ligatures during extraction so selection, search, copy, and TTS
    // operate on individual letters rather than a single multi-letter glyph box.
    if let Some(rep) = expand_ligature(ch) {
        let count = rep.chars().count();
        let [x0, y0, x1, y1] = rect_norm;
        let width = x1 - x0;
        for (i, expanded) in rep.chars().enumerate() {
            let cx0 = x0 + width * (i as f32 / count as f32);
            let cx1 = x0 + width * ((i + 1) as f32 / count as f32);
            out.push(TextCharBox {
                ch: expanded,
                rect_norm: [cx0, y0, cx1, y1],
                block_idx,
                line_idx,
            });
        }
    } else {
        out.push(TextCharBox {
            ch,
            rect_norm,
            block_idx,
            line_idx,
        });
    }
}

fn expand_ligature(ch: char) -> Option<&'static str> {
    match ch {
        '\u{FB00}' => Some("ff"),
        '\u{FB01}' => Some("fi"),
        '\u{FB02}' => Some("fl"),
        '\u{FB03}' => Some("ffi"),
        '\u{FB04}' => Some("ffl"),
        '\u{FB05}' | '\u{FB06}' => Some("st"),
        // Linux Libertine / Libertinus PUA discretionary ligatures, small caps, and oldstyle digits.
        '\u{E039}' => Some("ft"),
        '\u{E03A}' => Some("ck"),
        '\u{E03B}' => Some("ch"),
        '\u{E03C}' => Some("tt"),
        '\u{E048}' => Some("Qu"),
        '\u{E049}' => Some("Th"),
        '\u{E050}' => Some("&"),
        '\u{E051}' => Some("A"),
        '\u{E052}' => Some("B"),
        '\u{E053}' => Some("C"),
        '\u{E054}' => Some("D"),
        '\u{E055}' => Some("E"),
        '\u{E056}' => Some("F"),
        '\u{E057}' => Some("G"),
        '\u{E058}' => Some("H"),
        '\u{E059}' => Some("I"),
        '\u{E05A}' => Some("J"),
        '\u{E05B}' => Some("K"),
        '\u{E05C}' => Some("L"),
        '\u{E05D}' => Some("M"),
        '\u{E05E}' => Some("N"),
        '\u{E05F}' => Some("O"),
        '\u{E060}' => Some("P"),
        '\u{E061}' => Some("Q"),
        '\u{E062}' => Some("R"),
        '\u{E063}' => Some("S"),
        '\u{E064}' => Some("T"),
        '\u{E065}' => Some("U"),
        '\u{E066}' => Some("V"),
        '\u{E067}' => Some("W"),
        '\u{E068}' => Some("X"),
        '\u{E069}' => Some("Y"),
        '\u{E06A}' => Some("Z"),
        '\u{E06D}' => Some("-"),
        '\u{E118}' => Some("0"),
        '\u{E119}' => Some("1"),
        '\u{E11A}' => Some("2"),
        '\u{E11B}' => Some("3"),
        '\u{E11C}' => Some("4"),
        '\u{E11D}' => Some("5"),
        '\u{E11E}' => Some("6"),
        '\u{E11F}' => Some("7"),
        '\u{E120}' => Some("8"),
        '\u{E121}' => Some("9"),
        _ => None,
    }
}

pub fn push_expanded_char(out: &mut String, ch: char, lowercase: bool) {
    if lowercase && (ch == 'ß' || ch == 'ẞ') {
        // German sharp s folds to "ss" for case-insensitive search
        // (`to_lowercase` alone never matches a typed "ss").
        out.push_str("ss");
    } else if let Some(rep) = expand_ligature(ch) {
        if lowercase {
            for lc in rep.chars().flat_map(char::to_lowercase) {
                out.push(lc);
            }
        } else {
            out.push_str(rep);
        }
    } else if lowercase {
        for lc in ch.to_lowercase() {
            out.push(lc);
        }
    } else {
        out.push(ch);
    }
}

/// Normalize a selected `TextCharBox` slice, expanding typographic ligatures (`ﬁ` -> `fi`).
pub fn normalize_selected_text(chars: &[TextCharBox]) -> String {
    if chars.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(chars.len());
    let mut prev_block = chars[0].block_idx;
    let mut prev_line = chars[0].line_idx;
    let mut prev_line_start_x0 = chars[0].rect_norm[0];
    // Track whole-line geometry, not just the last glyph: block margin = min x0 in the block.
    let mut block_min_x0 = chars[0].rect_norm[0];
    let mut cur_line_max_h = chars[0].rect_norm[3] - chars[0].rect_norm[1];
    let mut cur_line_bottom = chars[0].rect_norm[3];
    // Set after de-hyphenating: swallow the joined line's leading whitespace so fragments join directly.
    let mut joining_hyphen = false;

    for (idx, box_ch) in chars.iter().enumerate() {
        let ch = box_ch.ch;
        let block_changed = box_ch.block_idx != prev_block;
        let line_changed = box_ch.line_idx != prev_line;
        if block_changed || line_changed {
            let prev_h = cur_line_max_h;
            let curr_h = box_ch.rect_norm[3] - box_ch.rect_norm[1];
            let degenerate = prev_h <= 0.0 || curr_h <= 0.0;
            let gap = box_ch.rect_norm[1] - cur_line_bottom;
            // First-line indent: previous line sat at the block margin and
            // this line starts ~1em (0.018 of page width) further right.
            let indented = !degenerate
                && prev_line_start_x0 <= block_min_x0 + 0.01
                && box_ch.rect_norm[0] > prev_line_start_x0 + 0.018;
            let para_break = if degenerate {
                block_changed
            } else if block_changed {
                // Flush block: a modest gap breaks, but a flush mid-sentence
                // continuation (gap ≈ line leading) does not.
                gap > 0.75 * prev_h || indented
            } else {
                // Same block: only a blank-line-sized gap (or indent) breaks.
                gap > 1.4 * prev_h || indented
            };
            // Reset per-line stats; the current char is folded in by the max-updates below.
            cur_line_max_h = curr_h;
            cur_line_bottom = box_ch.rect_norm[3];
            if block_changed {
                block_min_x0 = box_ch.rect_norm[0];
            }

            if para_break {
                while out.ends_with(' ') {
                    out.pop();
                }
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push_str("\n\n");
                }
                joining_hyphen = false;
            } else {
                let trimmed_end = out.trim_end_matches(' ');
                let next_non_ws = chars[idx..]
                    .iter()
                    .find(|c| c.block_idx == box_ch.block_idx && !c.ch.is_whitespace())
                    .map(|c| c.ch);
                // Computed before any pops below borrow `out` mutably.
                let is_soft_hyphen = is_soft_hyphen_join(trimmed_end, next_non_ws);
                let keep_hyphen = keep_soft_hyphen(trimmed_end, next_non_ws);

                if is_soft_hyphen {
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    if !keep_hyphen && ends_with_soft_hyphen(&out) {
                        out.pop();
                    }
                    joining_hyphen = true;
                } else {
                    joining_hyphen = false;
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    // Skip the separator when the new line starts with whitespace or
                    // joins two CJK characters across a line wrap.
                    let cjk_join = out.chars().last().is_some_and(is_cjk_char) && is_cjk_char(ch);
                    if !ch.is_whitespace() && !cjk_join && !out.is_empty() && !out.ends_with('\n') {
                        out.push(' ');
                    }
                }
            }
            prev_block = box_ch.block_idx;
            prev_line = box_ch.line_idx;
            prev_line_start_x0 = box_ch.rect_norm[0];
        }

        // Swallow leading whitespace after a de-hyphenated join or paragraph break:
        // no space inside the joined word, and none after `\n\n`.
        if !(ch.is_whitespace() && (joining_hyphen || out.ends_with('\n'))) {
            if !ch.is_whitespace() {
                joining_hyphen = false;
            }
            if ch == '\u{00A0}' {
                out.push(' ');
            } else {
                push_expanded_char(&mut out, ch, false);
            }
        }
        let h = box_ch.rect_norm[3] - box_ch.rect_norm[1];
        if h > cur_line_max_h {
            cur_line_max_h = h;
        }
        if box_ch.rect_norm[3] > cur_line_bottom {
            cur_line_bottom = box_ch.rect_norm[3];
        }
        if box_ch.rect_norm[0] < block_min_x0 {
            block_min_x0 = box_ch.rect_norm[0];
        }
    }

    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ligature_expansion_splits_bboxes() {
        let mut chars = Vec::new();
        push_char_boxes(&mut chars, '\u{FB01}', [0.10, 0.20, 0.30, 0.25], 0, 0);
        push_char_boxes(&mut chars, '\u{E049}', [0.40, 0.20, 0.60, 0.25], 0, 0);
        push_char_boxes(&mut chars, 'e', [0.60, 0.20, 0.70, 0.25], 0, 0);
        assert_eq!(chars.iter().map(|c| c.ch).collect::<String>(), "fiThe");
        assert!((chars[0].rect_norm[0] - 0.10).abs() < 1e-6);
        assert!((chars[0].rect_norm[2] - 0.20).abs() < 1e-6);
        assert!((chars[1].rect_norm[0] - 0.20).abs() < 1e-6);
        assert!((chars[1].rect_norm[2] - 0.30).abs() < 1e-6);
        assert!((chars[2].rect_norm[0] - 0.40).abs() < 1e-6);
        assert!((chars[2].rect_norm[2] - 0.50).abs() < 1e-6);
        assert!((chars[3].rect_norm[0] - 0.50).abs() < 1e-6);
        assert!((chars[3].rect_norm[2] - 0.60).abs() < 1e-6);
    }

    #[test]
    fn pua_small_caps_and_digits_expand() {
        let mut out = String::new();
        for ch in "\u{E05D}\u{E059}\u{E064} \u{E053}\u{E053}\u{E052}\u{E069}\u{E06D}\u{E063}\u{E051}\u{E11C}.\u{E118}".chars() {
            push_expanded_char(&mut out, ch, false);
        }
        assert_eq!(out, "MIT CCBY-SA4.0");
    }

    #[test]
    fn pua_ligatures_search_and_normalize() {
        let mut chars = Vec::new();
        for (i, ch) in "\u{E049}e Massachuse\u{E03C}s \u{E048}otation"
            .chars()
            .enumerate()
        {
            let x = i as f32 * 0.02;
            push_char_boxes(&mut chars, ch, [x, 0.10, x + 0.02, 0.12], 0, 0);
        }
        assert_eq!(
            normalize_selected_text(&chars),
            "The Massachusetts Quotation"
        );
    }

    fn bx(
        ch: char,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        block_idx: usize,
        line_idx: usize,
    ) -> TextCharBox {
        TextCharBox {
            ch,
            rect_norm: [x0, y0, x1, y1],
            block_idx: block_idx as u32,
            line_idx: line_idx as u32,
        }
    }

    fn word(s: &str, x0: f32, y0: f32, block: usize, line: usize) -> Vec<TextCharBox> {
        // 0.02 wide, 0.02 tall glyphs starting at (x0, y0).
        s.chars()
            .enumerate()
            .map(|(i, ch)| {
                let x = x0 + i as f32 * 0.02;
                bx(ch, x, y0, x + 0.02, y0 + 0.02, block, line)
            })
            .collect()
    }

    #[test]
    fn flush_paragraph_block_change_breaks() {
        // Block change with a modest gap (1.5x line height), flush left:
        // the common book style. Must break (regression case for geometry-only).
        let mut chars = word("end.", 0.10, 0.10, 0, 0);
        chars.extend(word("Next", 0.10, 0.15, 1, 0));
        assert_eq!(normalize_selected_text(&chars), "end.\n\nNext");
    }

    #[test]
    fn mid_sentence_block_split_joins() {
        // Block change with wrapped-line-sized gap (0.2x height) joins.
        let mut chars = word("mid", 0.10, 0.10, 0, 0);
        chars.extend(word("sentence", 0.10, 0.124, 1, 0));
        assert_eq!(normalize_selected_text(&chars), "mid sentence");
    }

    #[test]
    fn same_block_blank_line_breaks_and_indent_breaks() {
        // Blank-line-sized gap inside one block (gap 1.5x height).
        let mut chars = word("one", 0.10, 0.10, 0, 0);
        chars.extend(word("two", 0.10, 0.15, 0, 1));
        assert_eq!(normalize_selected_text(&chars), "one\n\ntwo");
        // First-line indent (~1em = 0.019) after a flush line, same block.
        let mut chars = word("one", 0.10, 0.10, 0, 0);
        chars.extend(word("two", 0.119, 0.125, 0, 1));
        assert_eq!(normalize_selected_text(&chars), "one\n\ntwo");
    }

    #[test]
    fn hyphen_join_keeps_hyphen_before_uppercase() {
        let mut chars = word("New-", 0.10, 0.10, 0, 0);
        chars.extend(word("York", 0.10, 0.125, 0, 1));
        assert_eq!(normalize_selected_text(&chars), "New-York");
        let mut chars = word("hy-", 0.10, 0.10, 0, 0);
        chars.extend(word("phen", 0.10, 0.125, 0, 1));
        assert_eq!(normalize_selected_text(&chars), "hyphen");
    }
}
