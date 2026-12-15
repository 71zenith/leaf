//! Keyboard visual mode, ported from zathura dev (`zathura/visual.c`):
//! caret + charwise/linewise selection over `PageTextData`, vim motions
//! and yank operators. Deviations: no image selection or `s` label jumps
//! yet, and the yank flash is a sticky highlight cleared on the next key
//! instead of a timed fade.

use super::*;

use crate::pane::visual::{
    OperatorRange, VisualKind, VisualMotion, VisualPos, VisualState, visual_caret_rect,
    visual_find, visual_index_at, visual_lines, visual_motion, visual_operator_range,
    visual_page_entry, visual_range, visual_word_object,
};
use crate::text::{PageTextData, merge_line_union_rects, normalize_selected_text};

impl AppState {
    fn visual_active_buffer(&self) -> Option<BufferId> {
        self.active_pane().buffer_id
    }

    pub(super) fn save_visual_last(&mut self) {
        if let Some(vis) = &self.visual
            && vis.has_selection()
        {
            let mut snap = vis.clone();
            snap.yank_pending = false;
            snap.pending_find = None;
            snap.pending_g = false;
            snap.pending_obj_around = None;
            snap.count = None;
            snap.flash = None;
            snap.label_typed = None;
            snap.label_targets.clear();
            self.visual_last = Some(snap);
        }
    }

    fn visual_selection_bounds(vis: &VisualState) -> (VisualPos, VisualPos) {
        if vis.anchor.page != vis.cursor.page
            && (vis.anchor.page, vis.anchor.idx) <= (vis.cursor.page, vis.cursor.idx)
        {
            (vis.anchor, vis.cursor)
        } else if vis.anchor.page != vis.cursor.page {
            (vis.cursor, vis.anchor)
        } else {
            let lo = vis.anchor.idx.min(vis.cursor.idx);
            let hi = vis.anchor.idx.max(vis.cursor.idx);
            (
                VisualPos {
                    page: vis.cursor.page,
                    idx: lo,
                },
                VisualPos {
                    page: vis.cursor.page,
                    idx: hi,
                },
            )
        }
    }

    /// Enter visual mode (or toggle kind when already active, like zathura).
    pub fn enter_visual(&mut self, kind: VisualKind, effects: &mut Vec<EngineEffect>) {
        if self.visual.is_some() {
            self.toggle_visual(kind);
            return;
        }
        let Some(bid) = self.visual_active_buffer() else {
            return;
        };
        let start_page = self.active_pane().active_page;
        let total = self.buffers.get(bid).map(|b| b.page_count()).unwrap_or(0) as u32;
        let mut page = start_page;
        let mut start_idx = 0usize;
        let mut found = false;
        while page < total {
            if let Some(text) = self.ensure_page_text(bid, page).cloned()
                && !text.chars.is_empty()
            {
                start_idx = self.visual_start_index(bid, page, &text);
                found = true;
                break;
            }
            page += 1;
        }
        if !found {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "No text found",
                format!("No text found from page {} on.", start_page + 1),
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }
        let pos = VisualPos {
            page,
            idx: start_idx,
        };
        self.visual = Some(VisualState::new(bid, pos, kind));
        if page != self.active_pane().active_page {
            self.jump_to_page(self.active_slot, page, 0.0, false);
        }
        self.mode = InputMode::Visual;
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    fn visual_start_index(&self, bid: BufferId, page: u32, text: &PageTextData) -> usize {
        // Start at the current search result when it is on this page.
        if self.search.buffer_id == Some(bid)
            && let Some(hit_idx) = self.search.active_hit
            && let Some(hit) = self.search.hits.get(hit_idx)
            && hit.page_idx == page
        {
            return visual_index_at(text, hit.norm_x, hit.norm_y);
        }
        // First non-blank character (stext may lead with blank blocks).
        text.chars
            .iter()
            .position(|c| !c.ch.is_whitespace())
            .unwrap_or(0)
    }

    pub fn exit_visual(&mut self) {
        if self.visual.is_some() {
            self.save_visual_last();
        }
        self.visual = None;
        if self.mode == InputMode::Visual {
            self.mode = InputMode::Normal;
        }
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub fn toggle_visual(&mut self, kind: VisualKind) {
        let Some(vis) = &mut self.visual else { return };
        vis.yank_pending = false;
        vis.pending_find = None;
        vis.pending_obj_around = None;
        vis.pending_g = false;
        vis.flash = None;
        if vis.kind == kind {
            vis.kind = VisualKind::Caret;
        } else {
            if vis.kind == VisualKind::Caret {
                vis.anchor = vis.cursor;
            }
            vis.kind = kind;
        }
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub fn reselect_visual(&mut self, effects: &mut Vec<EngineEffect>) {
        if self.visual.is_some() {
            return;
        }
        let Some(last) = self.visual_last.clone() else {
            let t = self.push_toast(NotifySeverity::Warn, "No previous selection", "");
            effects.push(EngineEffect::Toast(t));
            return;
        };
        if Some(last.buffer_id) != self.visual_active_buffer() {
            return;
        }
        let bid = last.buffer_id;
        let ok = [last.cursor, last.anchor].iter().all(|p| {
            self.ensure_page_text(bid, p.page)
                .is_some_and(|t| !t.chars.is_empty() && p.idx < t.chars.len())
        });
        if !ok {
            return;
        }
        self.visual = Some(last);
        self.mode = InputMode::Visual;
        if self
            .visual
            .as_ref()
            .is_some_and(|v| v.cursor.page != self.active_pane().active_page)
        {
            let page = self.visual.as_ref().expect("visual").cursor.page;
            self.jump_to_page(self.active_slot, page, 0.0, false);
        }
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    fn visual_swap(&mut self) {
        let Some(vis) = &mut self.visual else { return };
        vis.yank_pending = false;
        if !vis.has_selection() {
            return;
        }
        std::mem::swap(&mut vis.cursor, &mut vis.anchor);
        vis.curswant = -1.0;
    }

    /// Sorted (first, last) positions of the current selection.
    fn visual_bounds(&self) -> Option<(VisualPos, VisualPos)> {
        let vis = self.visual.as_ref()?;
        if !vis.has_selection() {
            return None;
        }
        Some(Self::visual_selection_bounds(vis))
    }

    fn visual_copy_range(
        &mut self,
        first: VisualPos,
        last: VisualPos,
        linewise: bool,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(bid) = self.visual.as_ref().map(|v| v.buffer_id) else {
            return;
        };
        let mut out = String::new();
        for page in first.page..=last.page {
            let Some(text) = self.ensure_page_text(bid, page).cloned() else {
                continue;
            };
            if text.chars.is_empty() {
                continue;
            }
            let (mut from, mut to) = if page == first.page && page == last.page {
                (first.idx, last.idx)
            } else if page == first.page {
                (first.idx, text.chars.len() - 1)
            } else if page == last.page {
                (0, last.idx)
            } else {
                (0, text.chars.len() - 1)
            };
            if linewise {
                if page == first.page {
                    from = visual_range(&text, VisualKind::Line, from, from).0;
                }
                if page == last.page {
                    to = visual_range(&text, VisualKind::Line, to, to).1;
                }
            }
            if from > to || to >= text.chars.len() {
                continue;
            }
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&normalize_selected_text(&text.chars[from..=to]));
        }
        while out.ends_with('\n') {
            out.pop();
        }
        if out.is_empty() {
            return;
        }
        // Record with the active pane's buffer (selection's buffer).
        self.record_yank(out.clone());
        effects.push(EngineEffect::CopyToClipboard(out));
    }

    fn visual_yank_selection(&mut self, lines: bool, effects: &mut Vec<EngineEffect>) {
        let Some((mut first, mut last)) = self.visual_bounds() else {
            return;
        };
        if lines {
            // Expand to whole lines (zathura visual_yank_selection(lines=true)).
            let bid = self.visual.as_ref().expect("visual").buffer_id;
            if let Some(t) = self.ensure_page_text(bid, first.page).cloned()
                && !t.chars.is_empty()
            {
                first.idx = visual_range(&t, VisualKind::Line, first.idx, first.idx).0;
            }
            if let Some(t) = self.ensure_page_text(bid, last.page).cloned()
                && !t.chars.is_empty()
            {
                last.idx = visual_range(&t, VisualKind::Line, last.idx, last.idx).1;
            }
        }
        self.visual_copy_range(first, last, false, effects);
        let t = self.push_toast(NotifySeverity::Ok, "Yanked selection", "");
        effects.push(EngineEffect::Toast(t));
        self.exit_visual();
    }

    /// Operator range over possibly several pages (zathura
    /// `visual_operator_range` at document level).
    fn visual_operator_bounds(
        &mut self,
        origin: VisualPos,
        range: OperatorRange,
    ) -> Option<(VisualPos, VisualPos)> {
        let vis = self.visual.as_ref()?;
        let cursor = vis.cursor;
        let forward = (origin.page, origin.idx) <= (cursor.page, cursor.idx);
        let (mut first, mut last) = if forward {
            (origin, cursor)
        } else {
            (cursor, origin)
        };
        let bid = vis.buffer_id;
        let first_text = self.ensure_page_text(bid, first.page)?.clone();
        let last_text = self.ensure_page_text(bid, last.page)?.clone();
        if first_text.chars.is_empty() || last_text.chars.is_empty() {
            return None;
        }
        if first.page == last.page {
            let (f, l) = visual_operator_range(&first_text, first.idx, last.idx, range)?;
            first.idx = f;
            last.idx = l;
            return Some((first, last));
        }
        match range {
            OperatorRange::Linewise => {
                first.idx = visual_range(&first_text, VisualKind::Line, first.idx, first.idx).0;
                last.idx = visual_range(&last_text, VisualKind::Line, last.idx, last.idx).1;
                Some((first, last))
            }
            OperatorRange::Inclusive => Some((first, last)),
            OperatorRange::Exclusive => {
                if last.idx != 0 {
                    last.idx = crate::pane::visual::visual_exclusive_end(&last_text, last.idx);
                    return Some((first, last));
                }
                // Ends at page start: take text before, up to its end.
                let mut page = last.page;
                while page > first.page {
                    page -= 1;
                    let text = self.ensure_page_text(bid, page)?.clone();
                    if text.chars.is_empty() {
                        continue;
                    }
                    last = VisualPos {
                        page,
                        idx: text.chars.len() - 1,
                    };
                    return (page != first.page || last.idx >= first.idx).then_some((first, last));
                }
                None
            }
        }
    }

    fn visual_flash_range(&mut self) {
        if let Some(vis) = &mut self.visual {
            vis.flash = None;
        }
    }

    fn visual_yank_range(
        &mut self,
        origin: VisualPos,
        range: OperatorRange,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some((first, last)) = self.visual_operator_bounds(origin, range) else {
            if let Some(vis) = &mut self.visual {
                vis.cursor = origin;
            }
            return;
        };
        self.visual_copy_range(first, last, false, effects);
        let Some(vis) = &mut self.visual else { return };
        vis.flash = Some((first, last));
        if (origin.page, origin.idx) < (vis.cursor.page, vis.cursor.idx) {
            vis.cursor = origin;
        }
        if range != OperatorRange::Linewise {
            vis.curswant = -1.0;
        }
        vis.anchor = vis.cursor;
    }

    /// zathura `visual_word_range`: yw/yw stop conditions at line/page ends.
    fn visual_word_range(&mut self, origin: VisualPos, big: bool) -> OperatorRange {
        let Some(vis) = self.visual.as_ref() else {
            return OperatorRange::Exclusive;
        };
        if (origin.page, origin.idx) >= (vis.cursor.page, vis.cursor.idx) {
            return OperatorRange::Exclusive;
        }
        let bid = vis.buffer_id;
        let cursor = vis.cursor;
        let Some(text) = self.ensure_page_text(bid, cursor.page).cloned() else {
            return OperatorRange::Exclusive;
        };
        if cursor.page != origin.page {
            return OperatorRange::Exclusive;
        }
        let pos = cursor.idx;
        let cls = crate::pane::visual::char_class_pub(&text, pos, big);
        let word_start = cls != 0
            && (pos == 0
                || crate::pane::visual::char_class_pub(&text, pos - 1, big) != cls
                || text.chars[pos - 1].block_idx != text.chars[pos].block_idx
                || text.chars[pos - 1].line_idx != text.chars[pos].line_idx);
        if pos == text.chars.len() - 1 && !word_start {
            return OperatorRange::Inclusive;
        }
        // Word motion landed at a line start past the origin line: stop at
        // the previous line's end (exclusive_end in the pure range fn).
        let _ = origin;
        OperatorRange::Exclusive
    }

    fn visual_yank_motion(
        &mut self,
        origin: VisualPos,
        motion: VisualMotion,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(vis) = self.visual.as_ref() else {
            return;
        };
        let moved = (origin.page, origin.idx) != (vis.cursor.page, vis.cursor.idx);
        let range = match motion {
            VisualMotion::Up | VisualMotion::Down => {
                if !moved {
                    return;
                }
                OperatorRange::Linewise
            }
            VisualMotion::Top | VisualMotion::Bottom => OperatorRange::Linewise,
            VisualMotion::WordEnd | VisualMotion::BigWordEnd | VisualMotion::LineEnd => {
                OperatorRange::Inclusive
            }
            VisualMotion::WordForward | VisualMotion::BigWordForward => {
                if moved {
                    self.visual_word_range(origin, motion == VisualMotion::BigWordForward)
                } else {
                    OperatorRange::Inclusive
                }
            }
            VisualMotion::Right => {
                if moved {
                    OperatorRange::Exclusive
                } else {
                    OperatorRange::Inclusive
                }
            }
            _ => OperatorRange::Exclusive,
        };
        self.visual_yank_range(origin, range, effects);
    }

    pub(super) fn visual_yank(&mut self, count: u32, effects: &mut Vec<EngineEffect>) {
        let Some(vis) = self.visual.clone() else {
            return;
        };
        if vis.has_selection() {
            self.visual_yank_selection(false, effects);
            return;
        }
        if !vis.yank_pending {
            if let Some(v) = &mut self.visual {
                v.yank_pending = true;
                v.yank_count = count;
            }
            return;
        }
        // Second y: yy — copy count lines from the caret, stay in visual.
        if let Some(v) = &mut self.visual {
            v.yank_pending = false;
        }
        let bid = vis.buffer_id;
        let Some(text) = self.ensure_page_text(bid, vis.cursor.page).cloned() else {
            return;
        };
        if text.chars.is_empty() {
            return;
        }
        let total = vis.yank_count.max(1).saturating_mul(count.max(1));
        let (first_idx, last_idx) = visual_lines(&text, vis.cursor.idx, total);
        let first = VisualPos {
            page: vis.cursor.page,
            idx: first_idx,
        };
        let last = VisualPos {
            page: vis.cursor.page,
            idx: last_idx,
        };
        self.visual_copy_range(first, last, false, effects);
        if let Some(v) = &mut self.visual {
            v.flash = Some((first, last));
        }
    }

    fn visual_yank_line_end(&mut self, count: u32, effects: &mut Vec<EngineEffect>) {
        let Some(vis) = self.visual.clone() else {
            return;
        };
        if vis.has_selection() {
            self.visual_yank_selection(true, effects);
            return;
        }
        if let Some(v) = &mut self.visual {
            v.yank_pending = true;
            v.yank_count = count;
        }
        self.visual_move(VisualMotion::LineEnd, 1, effects);
    }

    fn visual_cross_page(&mut self, motion: VisualMotion) -> bool {
        let Some(vis) = self.visual.clone() else {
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
        let total = self
            .buffers
            .get(vis.buffer_id)
            .map(|b| b.page_count())
            .unwrap_or(0) as u32;
        let mut page = vis.cursor.page;
        loop {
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
            let Some(text) = self.ensure_page_text(vis.buffer_id, page).cloned() else {
                return false;
            };
            if let Some(pos) = visual_page_entry(&text, motion, vis.curswant) {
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
    }

    fn visual_document_edge(&mut self, top: bool) -> bool {
        let Some(vis) = self.visual.clone() else {
            return false;
        };
        let total = self
            .buffers
            .get(vis.buffer_id)
            .map(|b| b.page_count())
            .unwrap_or(0) as u32;
        for i in 0..total {
            let page = if top { i } else { total - 1 - i };
            let Some(text) = self.ensure_page_text(vis.buffer_id, page).cloned() else {
                return false;
            };
            if text.chars.is_empty() {
                continue;
            }
            if let Some(v) = &mut self.visual {
                v.cursor.page = page;
                let mut cw = v.curswant;
                v.cursor.idx = visual_motion(
                    &text,
                    0,
                    if top {
                        VisualMotion::Top
                    } else {
                        VisualMotion::Bottom
                    },
                    &mut cw,
                );
                v.curswant = cw;
            }
            return true;
        }
        false
    }

    fn visual_apply_motion(&mut self, motion: VisualMotion, count: u32) {
        let mut remaining = count.max(1);
        while remaining > 0 {
            let Some(vis) = self.visual.clone() else {
                return;
            };
            let Some(text) = self
                .ensure_page_text(vis.buffer_id, vis.cursor.page)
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
            let mut pos = vis.cursor.idx;
            let mut cw = vis.curswant;
            let mut moved = false;
            while remaining > 0 {
                let next = visual_motion(&text, pos, motion, &mut cw);
                if next == pos {
                    break;
                }
                pos = next;
                moved = true;
                remaining -= 1;
            }
            if let Some(v) = &mut self.visual {
                v.curswant = cw;
                v.cursor.idx = pos;
            }
            if remaining == 0 {
                break;
            }
            let _ = moved;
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
        let Some(vis) = self.visual.clone() else {
            return;
        };
        let yank = vis.yank_pending;
        let origin = vis.cursor;
        let mut count = count.max(1);
        if yank {
            count = count.saturating_mul(vis.yank_count.max(1));
            if let Some(v) = &mut self.visual {
                v.yank_pending = false;
            }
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
        if let Some(v) = &mut self.visual
            && v.kind == VisualKind::Caret
        {
            v.anchor = v.cursor;
        }
        self.visual_ensure_visible();
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    fn visual_find_char(
        &mut self,
        c: char,
        forward: bool,
        till: bool,
        count: u32,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(vis) = self.visual.clone() else {
            return;
        };
        let yank = vis.yank_pending;
        let origin = vis.cursor;
        let mut count = count.max(1);
        if yank {
            count = count.saturating_mul(vis.yank_count.max(1));
        }
        if let Some(v) = &mut self.visual {
            v.yank_pending = false;
        }
        let bid = vis.buffer_id;
        let Some(text) = self.ensure_page_text(bid, vis.cursor.page).cloned() else {
            return;
        };
        if text.chars.is_empty() {
            return;
        }
        let repeat = c == '\0';
        let (ch, fwd, till2) = if repeat {
            let Some((lc, lf, lt)) = vis.find else { return };
            (lc, forward == lf, lt)
        } else {
            if let Some(v) = &mut self.visual {
                v.find = Some((c, forward, till));
            }
            (c, forward, till)
        };
        let repeat_flag = repeat;
        let pos = visual_find(&text, vis.cursor.idx, ch, fwd, till2, repeat_flag, count);
        if let Some(v) = &mut self.visual {
            v.cursor.idx = pos;
            v.curswant = -1.0;
        }
        if yank && pos != origin.idx {
            let range = if fwd {
                OperatorRange::Inclusive
            } else {
                OperatorRange::Exclusive
            };
            self.visual_yank_range(origin, range, effects);
        }
        if let Some(v) = &mut self.visual
            && v.kind == VisualKind::Caret
        {
            v.anchor = v.cursor;
        }
        self.visual_ensure_visible();
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    fn visual_select_word(
        &mut self,
        big: bool,
        around: bool,
        count: u32,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(vis) = self.visual.clone() else {
            return;
        };
        let yank = vis.yank_pending;
        let count = if yank {
            count.max(1).saturating_mul(vis.yank_count.max(1))
        } else {
            count
        };
        let bid = vis.buffer_id;
        let page = vis.cursor.page;
        if let Some(v) = &mut self.visual {
            v.yank_pending = false;
        }
        let Some(text) = self.ensure_page_text(bid, page).cloned() else {
            return;
        };
        if text.chars.is_empty() {
            return;
        }
        let (first, last) = visual_word_object(&text, vis.cursor.idx, big, around, count);
        if yank {
            let first_pos = VisualPos { page, idx: first };
            self.visual_copy_range(first_pos, VisualPos { page, idx: last }, false, effects);
            if let Some(v) = &mut self.visual {
                v.flash = Some((first_pos, VisualPos { page, idx: last }));
                v.cursor = first_pos;
                v.anchor = first_pos;
                v.curswant = -1.0;
            }
            self.visual_ensure_visible();
            self.schedule_renders_for_slot(self.active_slot);
            return;
        }
        if let Some(v) = &mut self.visual {
            v.kind = VisualKind::Char;
            v.anchor = VisualPos { page, idx: first };
            v.cursor = VisualPos { page, idx: last };
            v.curswant = -1.0;
        }
        self.visual_ensure_visible();
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    fn visual_ensure_visible(&mut self) {
        let Some(vis) = self.visual.clone() else {
            return;
        };
        let slot = self.active_slot;
        let (bid, active_page, anchor, just_jumped, last_viewport, view) = {
            let pane = self.layout.active_pane(slot);
            let Some(bid) = pane.buffer_id else { return };
            (
                bid,
                pane.active_page,
                pane.anchor,
                pane.just_jumped,
                pane.last_viewport,
                pane.effective_view(),
            )
        };
        if vis.buffer_id != bid {
            return;
        }
        let caret_page = vis.cursor.page;
        let text = self.ensure_page_text(bid, caret_page).cloned();
        let caret_norm_y = text
            .as_ref()
            .filter(|t| !t.chars.is_empty())
            .map(|t| {
                let rect = visual_caret_rect(t, vis.cursor.idx.min(t.chars.len() - 1));
                rect[1]
            })
            .unwrap_or(0.0);
        if caret_page != active_page {
            self.jump_to_page(slot, caret_page, caret_norm_y, false);
            return;
        }
        // Same page: scroll when the caret leaves the viewport window.
        let (vw, vh) = last_viewport;
        if vh <= 0.0 {
            return;
        }
        let metrics = self.layout_metrics();
        let (caret_doc_y, margin, active_page, new_anchor, visible_pages) = {
            let Some(buf) = self.buffers.get(bid) else {
                return;
            };
            let layout =
                compute_layout_with_metrics(buf, &view, anchor, just_jumped, vw, vh, metrics);
            let Some(row) = layout
                .rows
                .iter()
                .find(|r| r.pages.iter().any(|p| p.page_idx == caret_page))
            else {
                return;
            };
            let caret_doc_y = row.doc_y + caret_norm_y * row.height_px;
            let margin = (row.height_px * 0.05).min(60.0);
            let anchor = if caret_doc_y < layout.scroll_y + margin
                || caret_doc_y > layout.scroll_y + vh - margin
            {
                let target = (caret_doc_y - vh * 0.35).clamp(
                    0.0,
                    (layout.total_height_px + layout.overscroll_px - vh).max(0.0),
                );
                Some(crate::pane::layout::anchor_from_scroll(
                    &layout,
                    view.scroll_mode,
                    layout.scroll_x,
                    target,
                    vh,
                ))
            } else {
                None
            };
            // Pages intersecting the viewport, for text preloading below.
            let visible_pages: Vec<u32> = layout
                .rows
                .iter()
                .filter(|r| {
                    r.doc_y + r.height_px >= layout.scroll_y && r.doc_y <= layout.scroll_y + vh
                })
                .flat_map(|r| r.pages.iter().map(|pg| pg.page_idx))
                .collect();
            (
                caret_doc_y,
                margin,
                layout.active_page,
                anchor,
                visible_pages,
            )
        };
        let _ = caret_doc_y;
        let _ = margin;
        if let Some(anchor) = new_anchor {
            let pane_mut = self.layout.active_pane_mut(slot);
            pane_mut.anchor = anchor;
            pane_mut.active_page = active_page;
            pane_mut.just_jumped = false;
        }
        // Ensure texts for selection pages inside the viewport are cached
        // so their highlight rects can render.
        if let Some((first, last)) = self.visual_bounds() {
            for page in first.page..=last.page {
                if visible_pages.contains(&page) {
                    let _ = self.ensure_page_text(bid, page);
                }
            }
        }
    }

    /// Selection rects (normalized) for one page plus the caret rect.
    pub fn visual_page_rects(
        &self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> (Vec<[f32; 4]>, Option<[f32; 4]>) {
        let Some(vis) = &self.visual else {
            return (Vec::new(), None);
        };
        if vis.buffer_id != buffer_id {
            return (Vec::new(), None);
        }
        if let Some((image_page, image_rect)) = vis.image
            && image_page == page_idx
        {
            return (vec![image_rect], None);
        }
        let epoch = self
            .buffers
            .get(buffer_id)
            .map(|b| b.reload_epoch.0)
            .unwrap_or(0);
        let Some(text) = self.text_cache.get(&(buffer_id, epoch, page_idx)) else {
            return (Vec::new(), None);
        };
        if text.chars.is_empty() {
            return (Vec::new(), None);
        }
        let mut rects = Vec::new();
        let range = if vis.has_selection() {
            Some(Self::visual_selection_bounds(vis))
        } else {
            vis.flash
        };
        if let Some((first, last)) = range
            && page_idx >= first.page
            && page_idx <= last.page
        {
            let from = if page_idx == first.page { first.idx } else { 0 };
            let to = if page_idx == last.page {
                last.idx
            } else {
                text.chars.len() - 1
            };
            let (mut lo, mut hi) = (from.min(to), from.max(to));
            if vis.has_selection() && vis.kind == VisualKind::Line {
                lo = visual_range(text, VisualKind::Line, lo, lo).0;
                hi = visual_range(text, VisualKind::Line, hi, hi).1;
            }
            lo = lo.min(text.chars.len() - 1);
            hi = hi.min(text.chars.len() - 1);
            if lo <= hi {
                rects = merge_line_union_rects(&text.chars[lo..=hi]);
            }
        }
        let caret = if vis.cursor.page == page_idx {
            Some(visual_caret_rect(text, vis.cursor.idx))
        } else {
            None
        };
        (rects, caret)
    }

    /// Drop every pending visual sub-state (operator, find, chord, count)
    /// without exiting visual mode. Used for keys the router ignores so
    /// pendings cannot leak across an intervening cancelled chord.
    pub fn clear_visual_pendings(&mut self) {
        if let Some(v) = &mut self.visual {
            v.yank_pending = false;
            v.pending_find = None;
            v.pending_g = false;
            v.pending_obj_around = None;
            v.count = None;
            v.flash = None;
            v.label_typed = None;
            v.label_targets.clear();
        }
    }

    /// Images on a page (normalized rects), extracted on demand from
    /// the main-thread document handle and LRU-cached. Pages without
    /// a main doc (async-opened) yield no images.
    pub fn ensure_page_images(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> Option<std::sync::Arc<Vec<[f32; 4]>>> {
        let epoch = self.buffers.get(buffer_id)?.reload_epoch.0;
        let key = (buffer_id, epoch, page_idx);
        if let Some(hit) = self.image_cache.get(&key) {
            let arc = std::sync::Arc::clone(hit);
            self.image_cache_order.retain(|k| *k != key);
            self.image_cache_order.push_back(key);
            return Some(arc);
        }
        let (doc, mu_idx) = {
            let buf = self.buffers.get(buffer_id)?;
            (
                self.main_docs.get(&(buffer_id, epoch))?.clone(),
                buf.mupdf_page_index(page_idx as usize),
            )
        };
        let rects = crate::text::extract_page_images_from_doc(&doc, mu_idx).ok()?;
        let arc = std::sync::Arc::new(rects);
        self.image_cache.insert(key, std::sync::Arc::clone(&arc));
        self.image_cache_order.push_back(key);
        while self.image_cache_order.len() > 64 {
            let old = self.image_cache_order.pop_front()?;
            self.image_cache.remove(&old);
        }
        Some(arc)
    }

    /// `Ngg` / `NG` in visual mode: move the cursor to the top of
    /// 1-based page N (mirrors normal-mode count semantics; with a
    /// yank operator pending, yanks origin..target linewise).
    /// Positions the cursor directly instead of via `visual_move`
    /// (whose Top/Bottom special-case means *document* edges).
    fn visual_goto_page(&mut self, target: u32, effects: &mut Vec<EngineEffect>) {
        let Some(vis) = self.visual.clone() else {
            return;
        };
        let total = self
            .buffers
            .get(vis.buffer_id)
            .map(|b| b.page_count())
            .unwrap_or(0) as u32;
        if total == 0 {
            return;
        }
        let origin = vis.cursor;
        let yank = vis.yank_pending;
        if yank && let Some(v) = &mut self.visual {
            v.yank_pending = false;
        }
        // Resolve to the nearest text-bearing page at/after the
        // target (blank pages have no entry position to land on).
        let bid = vis.buffer_id;
        let mut eff = target.min(total - 1);
        let mut probe = eff;
        while probe < total
            && self
                .ensure_page_text(bid, probe)
                .is_none_or(|t| t.chars.is_empty())
        {
            probe += 1;
        }
        if probe < total {
            eff = probe;
        } else {
            let mut probe = eff;
            while probe > 0
                && self
                    .ensure_page_text(bid, probe)
                    .is_none_or(|t| t.chars.is_empty())
            {
                probe -= 1;
            }
            eff = probe;
        }
        let mut guard = 0u32;
        loop {
            let Some(v) = &self.visual else { return };
            let cur = v.cursor.page;
            if cur == eff || guard > total * 2 {
                break;
            }
            let moved = if eff > cur {
                self.visual_cross_page(VisualMotion::Down)
            } else {
                self.visual_cross_page(VisualMotion::Up)
            };
            if !moved {
                break;
            }
            guard += 1;
        }
        // Land exactly on the target page's first non-blank char.
        if let Some(text) = self.ensure_page_text(bid, eff).cloned()
            && !text.chars.is_empty()
            && let Some(v) = &mut self.visual
        {
            let mut cw = v.curswant;
            let idx = visual_motion(&text, 0, VisualMotion::Top, &mut cw);
            v.cursor = VisualPos { page: eff, idx };
            v.curswant = cw;
        }
        if yank {
            let motion = if eff >= origin.page {
                VisualMotion::Top
            } else {
                VisualMotion::Bottom
            };
            self.visual_yank_motion(origin, motion, effects);
        }
        if let Some(v) = &mut self.visual
            && v.kind == VisualKind::Caret
        {
            v.anchor = v.cursor;
        }
        self.visual_ensure_visible();
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    /// Lines for a visual PageUp/PageDown (full) or C-d/C-u (half):
    /// the portion of the cursor page's line count that fits the
    /// viewport (via the layout row height), instead of the whole
    /// page. Line counting is a single run-length pass.
    fn visual_page_step_lines(&mut self, full: bool) -> usize {
        let Some(vis) = self.visual.clone() else {
            return 1;
        };
        let Some(text) = self.ensure_page_text(vis.buffer_id, vis.cursor.page) else {
            return 1;
        };
        let mut total = 0usize;
        let mut prev: Option<(usize, usize)> = None;
        for c in &text.chars {
            let k = (c.block_idx, c.line_idx);
            if prev != Some(k) {
                total += 1;
                prev = Some(k);
            }
        }
        let total = total.max(1);
        // Fraction of the page-row visible in the viewport.
        let pane = self.layout.active_pane(self.active_slot);
        let (vw, vh) = pane.last_viewport;
        let fraction = pane
            .buffer_id
            .and_then(|bid| self.buffers.get(bid))
            .map(|buf| {
                let view = pane.effective_view();
                let layout = compute_layout_with_metrics(
                    buf,
                    &view,
                    pane.anchor,
                    pane.just_jumped,
                    vw,
                    vh,
                    self.layout_metrics(),
                );
                layout
                    .rows
                    .iter()
                    .flat_map(|r| r.pages.iter())
                    .find(|p| p.page_idx == vis.cursor.page)
                    .map(|p| (vh / p.height_px.max(1.0)).clamp(0.05, 1.0))
                    .unwrap_or(1.0)
            })
            .unwrap_or(1.0);
        let visible = (total as f32 * fraction).round().max(1.0) as usize;
        if full { visible } else { (visible / 2).max(1) }
    }

    fn visual_take_count(vis: &mut VisualState) -> u32 {
        let c = vis.count.take().unwrap_or(1);
        vis.count = None;
        c
    }

    /// Build `s` label targets for the visible pages: words (caret
    /// jumps) and images (selection), sorted in reading order and
    /// titled in a float listing (spatial labels are not drawn;
    /// the float is the label legend).
    fn visual_build_labels(&mut self) {
        let Some(vis) = self.visual.clone() else {
            return;
        };
        let bid = vis.buffer_id;
        let pane = self.layout.active_pane(self.active_slot).clone();
        let (vw, vh) = pane.last_viewport;
        let view = pane.effective_view();
        let layout = compute_layout_with_metrics(
            self.buffers.get(bid).expect("buffer"),
            &view,
            pane.anchor,
            pane.just_jumped,
            vw,
            vh,
            self.layout_metrics(),
        );
        let vis_top = layout.scroll_y;
        let vis_bot = layout.scroll_y + vh;
        let mut entries: Vec<(u32, f32, f32, crate::pane::visual::LabelTarget, String)> =
            Vec::new();
        for row in &layout.rows {
            if row.doc_y + row.height_px < vis_top || row.doc_y > vis_bot {
                continue;
            }
            for pg in &row.pages {
                let page = pg.page_idx;
                if let Some(text) = self.ensure_page_text(bid, page).cloned() {
                    // Word runs: maximal non-whitespace runs per line.
                    let mut i = 0usize;
                    while i < text.chars.len() {
                        if text.chars[i].ch.is_whitespace() {
                            i += 1;
                            continue;
                        }
                        let start = i;
                        let key = (text.chars[i].block_idx, text.chars[i].line_idx);
                        let mut word = String::new();
                        while i < text.chars.len()
                            && !text.chars[i].ch.is_whitespace()
                            && (text.chars[i].block_idx, text.chars[i].line_idx) == key
                        {
                            word.push(text.chars[i].ch);
                            i += 1;
                        }
                        let r = text.chars[start].rect_norm;
                        entries.push((
                            page,
                            r[1],
                            r[0],
                            crate::pane::visual::LabelTarget::Word { page, idx: start },
                            word,
                        ));
                    }
                }
                if let Some(images) = self.ensure_page_images(bid, page) {
                    for rect in images.iter() {
                        entries.push((
                            page,
                            rect[1],
                            rect[0],
                            crate::pane::visual::LabelTarget::Image { page, rect: *rect },
                            "image".to_owned(),
                        ));
                    }
                }
            }
        }
        entries.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| a.2.total_cmp(&b.2))
        });
        if entries.is_empty() {
            let t = self.push_toast(
                NotifySeverity::Info,
                "No labels",
                "No words or images on the visible pages",
            );
            self.pending_effects.push(EngineEffect::Toast(t));
            return;
        }
        let alphabet = self.config.raw.general.hint_chars.clone();
        let labels =
            crate::keymap::hints::generate_hint_labels_with_alphabet(entries.len(), &alphabet);
        let mut targets: Vec<(String, crate::pane::visual::LabelTarget)> = Vec::new();
        let mut lines: Vec<String> = Vec::new();
        for (label, (_, _, _, target, desc)) in labels.into_iter().zip(entries) {
            let shown: String = desc.chars().take(28).collect();
            let kind = match &target {
                crate::pane::visual::LabelTarget::Word { .. } => "",
                crate::pane::visual::LabelTarget::Image { .. } => "[image] ",
            };
            lines.push(format!("{label}  {kind}{shown}"));
            targets.push((label, target));
        }
        let full_text = lines.join("\n");
        if let Some(v) = &mut self.visual {
            v.image = None;
            v.yank_pending = false;
            if v.kind == VisualKind::Image {
                v.kind = VisualKind::Caret;
                v.anchor = v.cursor;
            }
            v.label_typed = Some(String::new());
            v.label_targets = targets;
        }
        let pane_id = pane.id;
        self.float = Some(FloatSurfaceState {
            pane_id,
            tier: FloatTier::Tier1Hover,
            anchor_pane_rect: [16.0, 16.0, 320.0, 0.0],
            preferred_w: 340.0,
            preferred_h: 260.0,
            hover_seq: self.hover_grace_seq,
            pointer_over_link: false,
            pointer_over_card: false,
            payload: FloatPayload::PipeOutput {
                title: "Labels \u{2014} type a label".to_owned(),
                source_page: vis.cursor.page,
                lines,
                scroll_line: 0,
                full_text,
            },
        });
    }

    fn visual_apply_label(&mut self, typed: &str, effects: &mut Vec<EngineEffect>) {
        let target = self.visual.as_ref().and_then(|v| {
            v.label_targets
                .iter()
                .find(|(l, _)| l == typed)
                .map(|(_, t)| t.clone())
        });
        if let Some(v) = &mut self.visual {
            v.label_typed = None;
            v.label_targets.clear();
        }
        self.float = None;
        match target {
            Some(crate::pane::visual::LabelTarget::Word { page, idx }) => {
                if let Some(v) = &mut self.visual {
                    v.image = None;
                    if v.kind == VisualKind::Image {
                        v.kind = VisualKind::Caret;
                    }
                    v.cursor = VisualPos { page, idx };
                    if v.kind == VisualKind::Caret {
                        v.anchor = v.cursor;
                    }
                    v.curswant = -1.0;
                }
            }
            Some(crate::pane::visual::LabelTarget::Image { page, rect }) => {
                let bid = self.visual.as_ref().map(|v| v.buffer_id);
                if let Some(v) = &mut self.visual {
                    v.kind = VisualKind::Image;
                    v.image = Some((page, rect));
                    v.cursor.page = page;
                    v.curswant = -1.0;
                }
                if let Some(bid) = bid
                    && let Some(text) = self.ensure_page_text(bid, page).cloned()
                    && !text.chars.is_empty()
                    && let Some(idx) = hit_test_char(&text, rect[0], rect[1])
                    && let Some(v) = &mut self.visual
                {
                    v.cursor.idx = idx;
                }
            }
            None => return,
        }
        self.visual_ensure_visible();
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
        let _ = effects;
    }

    fn visual_yank_image(&mut self, effects: &mut Vec<EngineEffect>) {
        let Some(vis) = self.visual.clone() else {
            return;
        };
        let Some((page, rect)) = vis.image else {
            return;
        };
        let bid = vis.buffer_id;
        let result = self.buffers.get(bid).and_then(|buf| {
            crate::pipe::rasterize_page_region_png(
                &buf.path,
                buf.format,
                &self.config.raw.epub.clone(),
                buf.mupdf_page_index(page as usize),
                rect,
            )
            .ok()
        });
        if let Some(v) = &mut self.visual {
            v.image = None;
            v.yank_pending = false;
            v.kind = VisualKind::Caret;
            v.anchor = v.cursor;
        }
        match result {
            Some(png) => {
                let text = png.display().to_string();
                self.record_yank(text.clone());
                effects.push(EngineEffect::CopyToClipboard(text));
                let t = self.push_toast(
                    NotifySeverity::Ok,
                    "Image copied",
                    "PNG path on clipboard (image bytes not copied)",
                );
                effects.push(EngineEffect::Toast(t));
            }
            None => {
                let t = self.push_toast(
                    NotifySeverity::Warn,
                    "Image copy failed",
                    "Could not rasterize the selected image region",
                );
                effects.push(EngineEffect::Toast(t));
            }
        }
        self.schedule_renders_for_slot(self.active_slot);
    }

    /// Handle one canonical key token in visual mode.
    pub fn on_visual_key(&mut self, token: &str, effects: &mut Vec<EngineEffect>) {
        if self.visual.is_none() {
            return;
        }
        self.visual_flash_range();
        // Pending `s` label typing.
        if self
            .visual
            .as_ref()
            .is_some_and(|v| v.label_typed.is_some())
        {
            if token == "BS" {
                if let Some(v) = &mut self.visual
                    && let Some(t) = &mut v.label_typed
                {
                    t.pop();
                }
                return;
            }
            if token.chars().count() == 1 {
                let typed_now = {
                    let v = self.visual.as_mut().expect("visual");
                    let t = v.label_typed.as_mut().expect("label mode");
                    t.push_str(token);
                    t.clone()
                };
                let exists = self.visual.as_ref().is_some_and(|v| {
                    v.label_targets
                        .iter()
                        .any(|(l, _)| l.starts_with(&typed_now))
                });
                let exact = self
                    .visual
                    .as_ref()
                    .is_some_and(|v| v.label_targets.iter().any(|(l, _)| l == &typed_now));
                if exact {
                    self.visual_apply_label(&typed_now, effects);
                } else if !exists {
                    if let Some(v) = &mut self.visual {
                        v.label_typed = None;
                        v.label_targets.clear();
                    }
                    self.float = None;
                }
            }
            return;
        }
        // Image selected: `y` copies it; any other key drops back to
        // the text caret next to the image and is reprocessed.
        if self.visual.as_ref().is_some_and(|v| v.image.is_some()) {
            if token == "y" {
                self.visual_yank_image(effects);
                return;
            }
            if let Some(v) = &mut self.visual {
                v.image = None;
                if v.kind == VisualKind::Image {
                    v.kind = VisualKind::Caret;
                    v.anchor = v.cursor;
                }
            }
        }
        // Pending find target character.
        if let Some((fwd, till)) = self.visual.as_ref().and_then(|v| v.pending_find) {
            self.visual.as_mut().expect("visual").pending_find = None;
            if token.chars().count() == 1 {
                let ch = token.chars().next().expect("single char");
                let count = {
                    let v = self.visual.as_mut().expect("visual");
                    Self::visual_take_count(v)
                };
                self.visual_find_char(ch, fwd, till, count, effects);
                return;
            }
            // Non-character key cancels the find (and its count); fall
            // through so arrows etc. still act as motions.
            if let Some(v) = &mut self.visual {
                v.count = None;
            }
        }
        // Pending text-object prefix (i/a).
        if let Some(around) = self.visual.as_ref().and_then(|v| v.pending_obj_around) {
            match token {
                "w" | "W" => {
                    let count = match &mut self.visual {
                        Some(v) => {
                            let c = Self::visual_take_count(v);
                            v.pending_obj_around = None;
                            c
                        }
                        None => 1,
                    };
                    self.visual_select_word(token == "W", around, count, effects);
                }
                _ => {
                    if let Some(v) = &mut self.visual {
                        v.pending_obj_around = None;
                        v.count = None;
                        v.yank_pending = false;
                    }
                }
            }
            return;
        }
        // Digits accumulate a count (0 alone is a motion).
        if token.chars().count() == 1 && token.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            let digit = token.chars().next().expect("digit").to_digit(10).unwrap();
            let vis = self.visual.as_mut().expect("visual");
            if digit == 0 && vis.count.is_none() {
                self.visual_move(VisualMotion::LineStart, 1, effects);
            } else {
                vis.count = Some((vis.count.unwrap_or(0) * 10 + digit).min(99_999));
            }
            return;
        }
        // Pending `g`.
        if self.visual.as_ref().is_some_and(|v| v.pending_g) {
            let (count, has_count) = match &mut self.visual {
                Some(v) => {
                    let hc = v.count.is_some();
                    let c = Self::visual_take_count(v);
                    v.pending_g = false;
                    (c, hc)
                }
                None => (1, false),
            };
            if token == "g" {
                if has_count {
                    self.visual_goto_page(count.saturating_sub(1), effects);
                } else {
                    self.visual_move(VisualMotion::Top, 1, effects);
                }
            } else if let Some(v) = &mut self.visual {
                // Invalid chord continuation cancels a pending yank too.
                v.yank_pending = false;
            }
            return;
        }
        if token == "s" {
            self.visual_build_labels();
            return;
        }
        let (count, has_count) = {
            let v = self.visual.as_mut().expect("visual");
            let hc = v.count.is_some();
            (Self::visual_take_count(v), hc)
        };
        // Page / half-page scrolls extend the selection like j/k x N.
        if let Some((down, full)) = match token {
            "PageDown" | "C-f" => Some((true, true)),
            "PageUp" | "C-b" => Some((false, true)),
            "C-d" => Some((true, false)),
            "C-u" => Some((false, false)),
            _ => None,
        } {
            let lines = self.visual_page_step_lines(full);
            let motion = if down {
                VisualMotion::Down
            } else {
                VisualMotion::Up
            };
            self.visual_move(motion, count.saturating_mul(lines as u32), effects);
            return;
        }
        if token == "G" {
            if has_count {
                self.visual_goto_page(count.saturating_sub(1), effects);
            } else {
                self.visual_move(VisualMotion::Bottom, 1, effects);
            }
            return;
        }
        let motion = match token {
            "h" | "Left" | "BS" => Some(VisualMotion::Left),
            "l" | "Right" => Some(VisualMotion::Right),
            "j" | "Down" => Some(VisualMotion::Down),
            "k" | "Up" => Some(VisualMotion::Up),
            "w" => Some(VisualMotion::WordForward),
            "b" => Some(VisualMotion::WordBackward),
            "e" => Some(VisualMotion::WordEnd),
            "W" => Some(VisualMotion::BigWordForward),
            "B" => Some(VisualMotion::BigWordBackward),
            "E" => Some(VisualMotion::BigWordEnd),
            "^" => Some(VisualMotion::LineFirstNonBlank),
            "$" => Some(VisualMotion::LineEnd),
            "G" => Some(VisualMotion::Bottom),
            "Home" => Some(VisualMotion::LineStart),
            "End" => Some(VisualMotion::LineEnd),
            _ => None,
        };
        if let Some(motion) = motion {
            self.visual_move(motion, count, effects);
            return;
        }
        match token {
            "g" => {
                if let Some(v) = &mut self.visual {
                    v.pending_g = true;
                    v.count = if count > 1 || v.count.is_some() {
                        Some(count)
                    } else {
                        None
                    };
                }
            }
            "v" => self.toggle_visual(VisualKind::Char),
            "V" => self.toggle_visual(VisualKind::Line),
            "o" => {
                self.visual_swap();
                self.visual_ensure_visible();
                self.schedule_renders_for_slot(self.active_slot);
            }
            "y" => self.visual_yank(count, effects),
            "Y" => self.visual_yank_line_end(count, effects),
            "f" | "F" | "t" | "T" => {
                let fwd = matches!(token, "f" | "t");
                let till = matches!(token, "t" | "T");
                if let Some(v) = &mut self.visual {
                    v.pending_find = Some((fwd, till));
                    v.count = Some(count);
                }
            }
            ";" => self.visual_find_char('\0', true, false, count, effects),
            "," => self.visual_find_char('\0', false, false, count, effects),
            "i" => {
                if let Some(v) = &mut self.visual {
                    v.pending_obj_around = Some(false);
                    v.count = Some(count);
                }
            }
            "a" => {
                if let Some(v) = &mut self.visual {
                    v.pending_obj_around = Some(true);
                    v.count = Some(count);
                }
            }
            _ => {
                // An invalid key cancels a pending yank operator (the count
                // was already taken above, so it clears too).
                if let Some(v) = &mut self.visual {
                    v.yank_pending = false;
                }
            }
        }
        self.refresh_selection_or_search_flag();
    }
}
