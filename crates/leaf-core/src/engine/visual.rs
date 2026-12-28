//! Keyboard visual mode (ported from zathura `visual.c`): caret plus
//! charwise/linewise selection over `PageTextData`, vim motions, and yank
//! operators. Deviations: no image selection or `s` label jumps, and the yank
//! flash is a sticky highlight cleared on the next key instead of a timed fade.

mod find;
mod motion;
mod yank;

use super::*;

use crate::pane::visual::{VisualKind, VisualMotion, VisualPos, VisualState, visual_index_at};
use crate::text::PageTextData;

impl AppState {
    fn visual_active_buffer(&self) -> Option<BufferId> {
        self.active_pane().buffer_id
    }

    /// Effective motion count: the typed count multiplied by a
    /// pending yank operator's count (both at least 1).
    fn visual_total_count(visual_state: &VisualState, count: u32) -> u32 {
        count.max(1).saturating_mul(visual_state.yank_count.max(1))
    }

    /// Shared tail of cursor motions: caret-kind selections keep
    /// anchor == cursor, then ensure visibility and re-render.
    fn finish_visual_move(&mut self) {
        if let Some(v) = &mut self.sel_vis.visual
            && v.kind == VisualKind::Caret
        {
            v.anchor = v.cursor;
        }
        self.visual_ensure_visible();
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub(super) fn save_visual_last(&mut self) {
        if let Some(visual_state) = &self.sel_vis.visual
            && visual_state.has_selection()
        {
            let mut snap = visual_state.clone();
            snap.yank_pending = false;
            snap.pending_find = None;
            snap.pending_g = false;
            snap.pending_obj_around = None;
            snap.count = None;
            snap.flash = None;
            self.sel_vis.visual_last = Some(snap);
        }
    }

    pub(super) fn visual_selection_bounds(visual_state: &VisualState) -> (VisualPos, VisualPos) {
        if visual_state.anchor.page != visual_state.cursor.page
            && (visual_state.anchor.page, visual_state.anchor.idx)
                <= (visual_state.cursor.page, visual_state.cursor.idx)
        {
            (visual_state.anchor, visual_state.cursor)
        } else if visual_state.anchor.page != visual_state.cursor.page {
            (visual_state.cursor, visual_state.anchor)
        } else {
            let lo = visual_state.anchor.idx.min(visual_state.cursor.idx);
            let hi = visual_state.anchor.idx.max(visual_state.cursor.idx);
            (
                VisualPos {
                    page: visual_state.cursor.page,
                    idx: lo,
                },
                VisualPos {
                    page: visual_state.cursor.page,
                    idx: hi,
                },
            )
        }
    }

    /// Enter visual mode (or toggle kind when already active, like zathura).
    pub fn enter_visual(&mut self, kind: VisualKind) {
        if self.sel_vis.visual.is_some() {
            self.toggle_visual(kind);
            return;
        }
        let Some(buffer_id) = self.visual_active_buffer() else {
            return;
        };
        let start_page = self.active_pane().active_page;
        let total = self.buffer_page_count(buffer_id);
        let mut page = start_page;
        let mut start_idx = 0usize;
        let mut found = false;
        while page < total {
            if let Some(text) = self.ensure_page_text_arc(buffer_id, page)
                && !text.chars.is_empty()
            {
                start_idx = self.visual_start_index(buffer_id, page, &text);
                found = true;
                break;
            }
            page += 1;
        }
        if !found {
            tracing::debug!(
                ?buffer_id,
                start_page = start_page + 1,
                "enter_visual found no text layer"
            );
            self.toast_warn(
                "No text found",
                format!("No text found from page {} on.", start_page + 1),
            );
            return;
        }
        let pos = VisualPos {
            page,
            idx: start_idx,
        };
        self.clear_visual_pendings();
        self.exit_submode_to_base();
        self.sel_vis.visual = Some(VisualState::new(buffer_id, pos, kind));
        tracing::debug!(?buffer_id, page = page + 1, ?kind, "entered visual mode");
        if page != self.active_pane().active_page {
            self.jump_to_page(self.active_slot, page, 0.0, false);
        }
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    fn visual_start_index(&self, buffer_id: BufferId, page: u32, text: &PageTextData) -> usize {
        // Start at the current search result when it is on this page.
        if self.search.state.buffer_id == Some(buffer_id)
            && let Some(hit_idx) = self.search.state.active_hit
            && let Some(hit) = self.search.state.hits.get(hit_idx)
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

    pub(super) fn exit_visual(&mut self) {
        if self.sel_vis.visual.is_some() {
            tracing::debug!("exiting visual mode");
            self.save_visual_last();
        }
        self.sel_vis.visual = None;
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub fn toggle_visual(&mut self, kind: VisualKind) {
        let Some(visual_state) = &mut self.sel_vis.visual else {
            return;
        };
        visual_state.yank_pending = false;
        visual_state.pending_find = None;
        visual_state.pending_obj_around = None;
        visual_state.pending_g = false;
        visual_state.flash = None;
        if visual_state.kind == kind {
            visual_state.kind = VisualKind::Caret;
        } else {
            if visual_state.kind == VisualKind::Caret {
                visual_state.anchor = visual_state.cursor;
            }
            visual_state.kind = kind;
        }
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub fn reselect_visual(&mut self) {
        if self.sel_vis.visual.is_some() {
            return;
        }
        let Some(last) = self.sel_vis.visual_last.clone() else {
            self.toast_warn("No previous selection", "");
            return;
        };
        if Some(last.buffer_id) != self.visual_active_buffer() {
            tracing::debug!(last_buffer = ?last.buffer_id, active_buffer = ?self.visual_active_buffer(), "reselect_visual skipped: buffer mismatch");
            return;
        }
        let buffer_id = last.buffer_id;
        let ok = [last.cursor, last.anchor].iter().all(|p| {
            self.ensure_page_text(buffer_id, p.page)
                .is_some_and(|t| !t.chars.is_empty() && p.idx < t.chars.len())
        });
        if !ok {
            return;
        }
        let page = last.cursor.page;
        self.sel_vis.visual = Some(last);
        if page != self.active_pane().active_page {
            self.jump_to_page(self.active_slot, page, 0.0, false);
        }
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    fn visual_swap(&mut self) {
        let Some(visual_state) = &mut self.sel_vis.visual else {
            return;
        };
        visual_state.yank_pending = false;
        if !visual_state.has_selection() {
            return;
        }
        std::mem::swap(&mut visual_state.cursor, &mut visual_state.anchor);
        visual_state.curswant = -1.0;
    }

    /// Sorted (first, last) positions of the current selection.
    pub(super) fn visual_bounds(&self) -> Option<(VisualPos, VisualPos)> {
        let visual_state = self.sel_vis.visual.as_ref()?;
        if !visual_state.has_selection() {
            return None;
        }
        Some(Self::visual_selection_bounds(visual_state))
    }

    /// Drop pending visual sub-state (operator, find, chord, count) without
    /// leaving visual mode, so pendings cannot leak across an ignored key.
    pub(super) fn clear_visual_pendings(&mut self) {
        if let Some(v) = &mut self.sel_vis.visual {
            v.yank_pending = false;
            v.pending_find = None;
            v.pending_g = false;
            v.pending_obj_around = None;
            v.pending_mark = None;
            v.count = None;
            v.flash = None;
        }
    }

    fn visual_take_count(visual_state: &mut VisualState) -> u32 {
        let c = visual_state.count.take().unwrap_or(1);
        visual_state.count = None;
        c
    }

    /// Handle one canonical key token in visual mode.
    pub fn on_visual_key(&mut self, token: &str) {
        let mut effects = Vec::new();
        self.on_visual_key_inner(token, &mut effects);
        self.pending_effects.extend(effects);
    }

    fn on_visual_key_inner(&mut self, token: &str, effects: &mut Vec<EngineEffect>) {
        if self.sel_vis.visual.is_none() {
            return;
        }
        self.visual_flash_range();
        if let Some((fwd, till)) = self.sel_vis.visual.as_ref().and_then(|v| v.pending_find) {
            if let Some(v) = &mut self.sel_vis.visual {
                v.pending_find = None;
            }
            if token.chars().count() == 1
                && let Some(ch) = token.chars().next()
            {
                let count = self
                    .sel_vis
                    .visual
                    .as_mut()
                    .map_or(1, Self::visual_take_count);
                self.visual_find_char(ch, fwd, till, count, effects);
                return;
            }
            // Non-character key cancels the find (and its count); fall
            // through so arrows etc. still act as motions.
            if let Some(v) = &mut self.sel_vis.visual {
                v.count = None;
            }
        }
        // Configured visual remaps (token -> token) apply to motion /
        // operator keys only; a pending find target above was already
        // consumed literally.
        let remapped = self.config.raw.keymap.visual_remap.get(token).cloned();
        let token: &str = remapped.as_deref().unwrap_or(token);
        // Pending mark set (`m<a-z>`) or jump (`'<a-z>` / `` `<a-z> ``) inside Visual mode.
        if let Some(is_set) = self.sel_vis.visual.as_ref().and_then(|v| v.pending_mark) {
            if let Some(v) = &mut self.sel_vis.visual {
                v.pending_mark = None;
                v.count = None;
            }
            if token.chars().count() == 1
                && let Some(ch) = token.chars().next()
                && ch.is_ascii_alphabetic()
            {
                if is_set {
                    self.visual_set_mark(ch);
                } else {
                    self.visual_jump_mark(ch);
                }
            }
            return;
        }
        if let Some(around) = self
            .sel_vis
            .visual
            .as_ref()
            .and_then(|v| v.pending_obj_around)
        {
            let count = match &mut self.sel_vis.visual {
                Some(v) => {
                    let c = Self::visual_take_count(v);
                    v.pending_obj_around = None;
                    c
                }
                None => 1,
            };
            match token {
                "w" | "W" => self.visual_select_word(token == "W", around, count, effects),
                "p" => self.visual_select_paragraph(count, effects),
                "s" => self.visual_select_sentence(around, count, effects),
                "\"" => self.visual_select_delimited('"', '"', around, effects),
                "'" => self.visual_select_delimited('\'', '\'', around, effects),
                "`" => self.visual_select_delimited('`', '`', around, effects),
                "(" | ")" | "b" => self.visual_select_delimited('(', ')', around, effects),
                "[" | "]" => self.visual_select_delimited('[', ']', around, effects),
                "{" | "}" | "B" => self.visual_select_delimited('{', '}', around, effects),
                _ => {
                    if let Some(v) = &mut self.sel_vis.visual {
                        v.yank_pending = false;
                    }
                }
            }
            return;
        }
        // Digits accumulate a count (0 alone is a motion).
        if token.chars().count() == 1
            && let Some(digit) = token.chars().next().and_then(|c| c.to_digit(10))
        {
            let Some(visual_state) = &mut self.sel_vis.visual else {
                return;
            };
            if digit == 0 && visual_state.count.is_none() {
                self.visual_move(VisualMotion::LineStart, 1, effects);
            } else {
                visual_state.count =
                    Some((visual_state.count.unwrap_or(0) * 10 + digit).min(99_999));
            }
            return;
        }
        if self.sel_vis.visual.as_ref().is_some_and(|v| v.pending_g) {
            let (count, has_count) = match &mut self.sel_vis.visual {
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
            } else if let Some(v) = &mut self.sel_vis.visual {
                // Invalid chord continuation cancels a pending yank too.
                v.yank_pending = false;
            }
            return;
        }
        let Some(v) = &mut self.sel_vis.visual else {
            return;
        };
        let has_count = v.count.is_some();
        let count = Self::visual_take_count(v);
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
                if let Some(v) = &mut self.sel_vis.visual {
                    v.pending_g = true;
                    v.count = if has_count { Some(count) } else { None };
                }
            }
            "v" => self.toggle_visual(VisualKind::Char),
            "V" => self.toggle_visual(VisualKind::Line),
            "o" => {
                self.visual_swap();
                self.visual_ensure_visible();
                self.schedule_renders_for_slot(self.active_slot);
            }
            "K" => self.lookup_visual_dict(),
            "H" => {
                // `highlight_add` already exits visual mode when a highlight is created;
                // do not kick the user out of Caret mode when there is no selection.
                self.highlight_add(String::new());
            }
            "y" => self.visual_yank(count, effects),
            "Y" => self.visual_yank_line_end(count, effects),
            "f" | "F" | "t" | "T" => {
                let fwd = matches!(token, "f" | "t");
                let till = matches!(token, "t" | "T");
                if let Some(v) = &mut self.sel_vis.visual {
                    v.pending_find = Some((fwd, till));
                    v.count = Some(count);
                }
            }
            ";" => self.visual_find_char('\0', true, false, count, effects),
            "," => self.visual_find_char('\0', false, false, count, effects),
            "i" => {
                if let Some(v) = &mut self.sel_vis.visual {
                    v.pending_obj_around = Some(false);
                    v.count = Some(count);
                }
            }
            "a" => {
                if let Some(v) = &mut self.sel_vis.visual {
                    v.pending_obj_around = Some(true);
                    v.count = Some(count);
                }
            }
            "m" => {
                if let Some(v) = &mut self.sel_vis.visual {
                    v.pending_mark = Some(true);
                }
            }
            "'" | "`" => {
                if let Some(v) = &mut self.sel_vis.visual {
                    v.pending_mark = Some(false);
                }
            }
            _ => {
                // An invalid key cancels a pending yank operator (the count
                // was already taken above, so it clears too).
                if let Some(v) = &mut self.sel_vis.visual {
                    v.yank_pending = false;
                }
            }
        }
        self.refresh_selection_or_search_flag();
    }
}
