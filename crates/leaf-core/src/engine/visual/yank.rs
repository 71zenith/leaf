use super::super::*;

use crate::pane::visual::{
    OperatorRange, VisualKind, VisualMotion, VisualPos, visual_lines, visual_operator_range,
    visual_range,
};
use crate::text::normalize_selected_text;

impl AppState {
    /// Text of a visual range, without clipboard side effects
    /// (pipes consume selections the same way yank does).
    pub(in crate::engine) fn visual_range_text(
        &mut self,
        first: VisualPos,
        last: VisualPos,
        linewise: bool,
    ) -> String {
        let Some(buffer_id) = self.visual.as_ref().map(|v| v.buffer_id) else {
            return String::new();
        };
        let mut out = String::new();
        for page in first.page..=last.page {
            let Some(text) = self.ensure_page_text_arc(buffer_id, page) else {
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
        out
    }

    pub(super) fn visual_copy_range(
        &mut self,
        first: VisualPos,
        last: VisualPos,
        linewise: bool,
        effects: &mut Vec<EngineEffect>,
    ) -> usize {
        let out = self.visual_range_text(first, last, linewise);
        if out.is_empty() {
            return 0;
        }
        // Record with the active pane's buffer (selection's buffer).
        self.yank_to_clipboard(out, effects)
    }

    fn visual_yank_selection(&mut self, lines: bool, effects: &mut Vec<EngineEffect>) {
        let Some((mut first, mut last)) = self.visual_bounds() else {
            return;
        };
        let linewise = lines
            || self
                .visual
                .as_ref()
                .is_some_and(|v| v.kind == VisualKind::Line);
        if linewise {
            // Expand to whole lines (zathura visual_yank_selection(lines=true)).
            let Some(v) = self.visual.as_ref() else {
                return;
            };
            let buffer_id = v.buffer_id;
            if let Some(t) = self.ensure_page_text_arc(buffer_id, first.page)
                && !t.chars.is_empty()
            {
                first.idx = visual_range(&t, VisualKind::Line, first.idx, first.idx).0;
            }
            if let Some(t) = self.ensure_page_text_arc(buffer_id, last.page)
                && !t.chars.is_empty()
            {
                last.idx = visual_range(&t, VisualKind::Line, last.idx, last.idx).1;
            }
        }
        let yank_chars = self.visual_copy_range(first, last, false, effects);
        if yank_chars > 0 {
            tracing::debug!(yank_chars, linewise, "yanked visual selection");
            self.push_toast(
                NotifySeverity::Ok,
                "Yanked selection",
                format!("{yank_chars} chars"),
            );
        }
        self.exit_visual();
    }

    /// Operator range over possibly several pages (zathura
    /// `visual_operator_range` at document level).
    fn visual_operator_bounds(
        &mut self,
        origin: VisualPos,
        range: OperatorRange,
    ) -> Option<(VisualPos, VisualPos)> {
        let visual_state = self.visual.as_ref()?;
        let cursor = visual_state.cursor;
        let forward = (origin.page, origin.idx) <= (cursor.page, cursor.idx);
        let (mut first, mut last) = if forward {
            (origin, cursor)
        } else {
            (cursor, origin)
        };
        let buffer_id = visual_state.buffer_id;
        let first_text = self.ensure_page_text_arc(buffer_id, first.page)?;
        let last_text = self.ensure_page_text_arc(buffer_id, last.page)?;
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
                    let text = self.ensure_page_text_arc(buffer_id, page)?;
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

    pub(super) fn visual_flash_range(&mut self) {
        if let Some(visual_state) = &mut self.visual {
            visual_state.flash = None;
        }
    }

    pub(super) fn visual_yank_range(
        &mut self,
        origin: VisualPos,
        range: OperatorRange,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some((first, last)) = self.visual_operator_bounds(origin, range) else {
            if let Some(visual_state) = &mut self.visual {
                visual_state.cursor = origin;
            }
            return;
        };
        self.visual_copy_range(first, last, false, effects);
        let Some(visual_state) = &mut self.visual else {
            return;
        };
        visual_state.flash = Some((first, last));
        if (origin.page, origin.idx) < (visual_state.cursor.page, visual_state.cursor.idx) {
            visual_state.cursor = origin;
        }
        if range != OperatorRange::Linewise {
            visual_state.curswant = -1.0;
        }
        visual_state.anchor = visual_state.cursor;
    }

    /// zathura `visual_word_range`: yank-word stop conditions at line/page ends.
    fn visual_word_range(&mut self, origin: VisualPos, big: bool) -> OperatorRange {
        let Some(visual_state) = self.visual.as_ref() else {
            return OperatorRange::Exclusive;
        };
        if (origin.page, origin.idx) >= (visual_state.cursor.page, visual_state.cursor.idx) {
            return OperatorRange::Exclusive;
        }
        let buffer_id = visual_state.buffer_id;
        let cursor = visual_state.cursor;
        let Some(text) = self.ensure_page_text_arc(buffer_id, cursor.page) else {
            return OperatorRange::Exclusive;
        };
        if cursor.page != origin.page {
            return OperatorRange::Exclusive;
        }
        let pos = cursor.idx;
        if text.chars.is_empty() || pos >= text.chars.len() {
            return OperatorRange::Exclusive;
        }
        let cls = crate::pane::visual::char_class(&text, pos, big);
        let word_start = cls != 0
            && (pos == 0
                || crate::pane::visual::char_class(&text, pos - 1, big) != cls
                || text.chars[pos - 1].block_idx != text.chars[pos].block_idx
                || text.chars[pos - 1].line_idx != text.chars[pos].line_idx);
        if pos == text.chars.len() - 1 && !word_start {
            return OperatorRange::Inclusive;
        }
        // Word motion landed at a line start past the origin line: stop at
        // the previous line's end (exclusive_end in the pure range fn).
        OperatorRange::Exclusive
    }

    pub(super) fn visual_yank_motion(
        &mut self,
        origin: VisualPos,
        motion: VisualMotion,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(visual_state) = self.visual.as_ref() else {
            return;
        };
        let moved =
            (origin.page, origin.idx) != (visual_state.cursor.page, visual_state.cursor.idx);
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
        let Some(visual_state) = self.visual.clone() else {
            return;
        };
        if visual_state.has_selection() {
            self.visual_yank_selection(false, effects);
            return;
        }
        if !visual_state.yank_pending {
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
        let buffer_id = visual_state.buffer_id;
        let Some(text) = self
            .ensure_page_text(buffer_id, visual_state.cursor.page)
            .cloned()
        else {
            return;
        };
        if text.chars.is_empty() {
            return;
        }
        let total = Self::visual_total_count(&visual_state, count);
        let (first_idx, last_idx) = visual_lines(&text, visual_state.cursor.idx, total);
        let first = VisualPos {
            page: visual_state.cursor.page,
            idx: first_idx,
        };
        let last = VisualPos {
            page: visual_state.cursor.page,
            idx: last_idx,
        };
        self.visual_copy_range(first, last, false, effects);
        if let Some(v) = &mut self.visual {
            v.flash = Some((first, last));
        }
    }

    pub(super) fn visual_yank_line_end(&mut self, count: u32, effects: &mut Vec<EngineEffect>) {
        let Some(visual_state) = self.visual.clone() else {
            return;
        };
        if visual_state.has_selection() {
            self.visual_yank_selection(true, effects);
            return;
        }
        if let Some(v) = &mut self.visual {
            v.yank_pending = true;
            v.yank_count = count;
        }
        self.visual_move(VisualMotion::LineEnd, 1, effects);
    }
}
