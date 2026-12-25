use super::super::*;

use crate::pane::visual::{VisualMotion, VisualPos, visual_motion, visual_page_entry};

impl AppState {
    fn visual_cross_page(&mut self, motion: VisualMotion) -> bool {
        // Only motions with a page-entry position may walk pages: others
        // (Left/Right/Home/$ at a boundary) would extract the whole document
        // and still fail.
        if !matches!(
            motion,
            VisualMotion::Down
                | VisualMotion::Up
                | VisualMotion::WordForward
                | VisualMotion::WordEnd
                | VisualMotion::BigWordForward
                | VisualMotion::BigWordEnd
                | VisualMotion::WordBackward
                | VisualMotion::BigWordBackward
        ) {
            return false;
        }
        let Some(visual_state) = self.visual.clone() else {
            return false;
        };
        let forward = matches!(
            motion,
            VisualMotion::Down
                | VisualMotion::WordForward
                | VisualMotion::WordEnd
                | VisualMotion::BigWordForward
                | VisualMotion::BigWordEnd
        );
        let total = self.buffer_page_count(visual_state.buffer_id);
        let mut page = visual_state.cursor.page;
        // Bound the walk: crossing hundreds of blank pages (image-only
        // CBZ spreads) must not freeze the UI extracting every page.
        for _ in 0..crate::config::constants::VISUAL_WALK_CAP {
            if forward {
                page += 1;
                if page >= total {
                    return false;
                }
            } else {
                if page == 0 {
                    return false;
                }
                page -= 1;
            }
            let Some(text) = self.ensure_page_text_arc(visual_state.buffer_id, page) else {
                return false;
            };
            if let Some(pos) = visual_page_entry(&text, motion, visual_state.curswant) {
                if let Some(v) = &mut self.visual {
                    v.cursor = VisualPos { page, idx: pos };
                }
                return true;
            }
            if forward && page + 1 >= total {
                return false;
            }
            if !forward && page == 0 {
                return false;
            }
        }
        tracing::warn!(
            buffer_id = ?visual_state.buffer_id,
            cap = crate::config::constants::VISUAL_WALK_CAP,
            ?motion,
            "visual cross-page walk hit cap without finding text"
        );
        false
    }

    fn visual_document_edge(&mut self, top: bool) -> bool {
        let Some(visual_state) = self.visual.clone() else {
            return false;
        };
        let total = self.buffer_page_count(visual_state.buffer_id);
        for i in 0..total {
            let page = if top { i } else { total - 1 - i };
            let Some(text) = self.ensure_page_text_arc(visual_state.buffer_id, page) else {
                return false;
            };
            if text.chars.is_empty() {
                continue;
            }
            if let Some(v) = &mut self.visual {
                v.cursor.page = page;
                let mut curswant = v.curswant;
                v.cursor.idx = visual_motion(
                    &text,
                    0,
                    if top {
                        VisualMotion::Top
                    } else {
                        VisualMotion::Bottom
                    },
                    &mut curswant,
                );
                v.curswant = curswant;
            }
            return true;
        }
        false
    }

    fn visual_apply_motion(&mut self, motion: VisualMotion, count: u32) {
        let mut remaining = count.max(1);
        while remaining > 0 {
            let Some(visual_state) = self.visual.clone() else {
                return;
            };
            let Some(text) = self
                .ensure_page_text(visual_state.buffer_id, visual_state.cursor.page)
                .cloned()
            else {
                return;
            };
            if text.chars.is_empty() {
                if !self.visual_cross_page(motion) {
                    break;
                }
                continue;
            }
            // Apply all remaining motions on this page against the one
            // cloned text (no per-step reload); reload only on page change.
            let mut pos = visual_state.cursor.idx;
            let mut curswant = visual_state.curswant;
            while remaining > 0 {
                let next = visual_motion(&text, pos, motion, &mut curswant);
                if next == pos {
                    break;
                }
                pos = next;
                remaining -= 1;
            }
            if let Some(v) = &mut self.visual {
                v.curswant = curswant;
                v.cursor.idx = pos;
            }
            if remaining == 0 {
                break;
            }
            // The crossing itself is the landing spot of one motion
            // step on the next page; charge it against the count.
            if self.visual_cross_page(motion) {
                remaining = remaining.saturating_sub(1);
            } else {
                break;
            }
        }
    }

    pub fn visual_move(
        &mut self,
        motion: VisualMotion,
        count: u32,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(visual_state) = self.visual.clone() else {
            return;
        };
        let yank = visual_state.yank_pending;
        let origin = visual_state.cursor;
        let mut count = if yank {
            Self::visual_total_count(&visual_state, count)
        } else {
            count.max(1)
        };
        if yank && let Some(v) = &mut self.visual {
            v.yank_pending = false;
        }
        if matches!(motion, VisualMotion::Top | VisualMotion::Bottom) {
            self.visual_document_edge(motion == VisualMotion::Top);
        } else {
            if motion == VisualMotion::LineEnd && count > 1 {
                self.visual_apply_motion(VisualMotion::Down, count - 1);
                count = 1;
            }
            self.visual_apply_motion(motion, count);
        }
        if yank {
            self.visual_yank_motion(origin, motion, effects);
        }
        self.finish_visual_move();
    }

    /// `Ngg`/`NG`: move to the top of 1-based page N, yanking origin..target
    /// linewise when an operator is pending. Positions directly because
    /// `visual_move`'s Top/Bottom mean *document* edges.
    pub(super) fn visual_goto_page(&mut self, target: u32, effects: &mut Vec<EngineEffect>) {
        let Some(visual_state) = self.visual.clone() else {
            return;
        };
        let total = self.buffer_page_count(visual_state.buffer_id);
        if total == 0 {
            return;
        }
        let origin = visual_state.cursor;
        let yank = visual_state.yank_pending;
        if yank && let Some(v) = &mut self.visual {
            v.yank_pending = false;
        }
        // Resolve to the nearest text-bearing page at/after the
        // target (blank pages have no entry position to land on).
        let buffer_id = visual_state.buffer_id;
        // Probe for the nearest text-bearing page, bounded so an image-only
        // CBZ cannot extract every page just to find nothing.
        let probe_cap = crate::config::constants::VISUAL_PROBE_CAP;
        let mut effective_page = target.min(total - 1);
        let mut probe = effective_page;
        let mut scanned = 0usize;
        while probe < total
            && scanned < probe_cap
            && self
                .ensure_page_text(buffer_id, probe)
                .is_none_or(|t| t.chars.is_empty())
        {
            probe += 1;
            scanned += 1;
        }
        if probe < total && scanned < probe_cap {
            effective_page = probe;
        } else {
            let mut probe = effective_page;
            let mut scanned = 0usize;
            while probe > 0
                && scanned < probe_cap
                && self
                    .ensure_page_text(buffer_id, probe)
                    .is_none_or(|t| t.chars.is_empty())
            {
                probe -= 1;
                scanned += 1;
            }
            if scanned < probe_cap {
                effective_page = probe;
            } else {
                tracing::warn!(
                    ?buffer_id,
                    target = target + 1,
                    probe_cap,
                    "visual_goto_page text probe hit cap"
                );
            }
        }
        // Land exactly on the target page's first non-blank char
        // (or the page origin when it has no text at all).
        if let Some(v) = &mut self.visual {
            v.cursor = VisualPos {
                page: effective_page,
                idx: 0,
            };
        }
        if let Some(text) = self.ensure_page_text_arc(buffer_id, effective_page)
            && !text.chars.is_empty()
            && let Some(v) = &mut self.visual
        {
            let mut curswant = v.curswant;
            let idx = visual_motion(&text, 0, VisualMotion::Top, &mut curswant);
            v.cursor = VisualPos {
                page: effective_page,
                idx,
            };
            v.curswant = curswant;
        }
        if yank {
            let motion = if effective_page >= origin.page {
                VisualMotion::Top
            } else {
                VisualMotion::Bottom
            };
            self.visual_yank_motion(origin, motion, effects);
        }
        self.finish_visual_move();
    }

    /// Lines for PageUp/PageDown (full) or C-d/C-u (half): the part of the
    /// page's line count that fits the viewport, via the layout row height.
    pub(super) fn visual_page_step_lines(&mut self, full: bool) -> usize {
        let Some(visual_state) = self.visual.clone() else {
            return 1;
        };
        let Some(text) = self.ensure_page_text(visual_state.buffer_id, visual_state.cursor.page)
        else {
            return 1;
        };
        let mut total = 0usize;
        let mut prev: Option<(u32, u32)> = None;
        for c in &text.chars {
            let k = (c.block_idx, c.line_idx);
            if prev != Some(k) {
                total += 1;
                prev = Some(k);
            }
        }
        let total = total.max(1);
        // Fraction of the page-row visible in the viewport.
        let fraction = self
            .try_active_layout()
            .map(|layout| {
                layout
                    .rows
                    .iter()
                    .flat_map(|r| r.pages.iter())
                    .find(|p| p.page_idx == visual_state.cursor.page)
                    .map(|p| (layout.viewport_h / p.height_px.max(1.0)).clamp(0.05, 1.0))
                    .unwrap_or(1.0)
            })
            .unwrap_or(1.0);
        let visible = (total as f32 * fraction).round().max(1.0) as usize;
        if full { visible } else { (visible / 2).max(1) }
    }
}
