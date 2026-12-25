//! Keyboard text selection (visual mode), ported from zathura's `visual.c`:
//! caret motions, charwise/linewise selections, vim-style yank operators.
//! Zathura models newlines as `'\n'` chars; leaf groups chars by
//! `(block_idx, line_idx)`, so newline checks become line-key boundary checks.

use crate::text::PageTextData;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualKind {
    Caret,
    Char,
    Line,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualMotion {
    Left,
    Right,
    Up,
    Down,
    WordForward,
    WordBackward,
    WordEnd,
    BigWordForward,
    BigWordBackward,
    BigWordEnd,
    LineStart,
    LineFirstNonBlank,
    LineEnd,
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorRange {
    Exclusive,
    Inclusive,
    Linewise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisualPos {
    pub page: u32,
    pub idx: usize,
}

/// Visual-mode state held by the engine while active.
#[derive(Debug, Clone)]
pub struct VisualState {
    pub buffer_id: crate::buffer::BufferId,
    pub cursor: VisualPos,
    pub anchor: VisualPos,
    pub kind: VisualKind,
    /// Horizontal (normalized) position remembered across consecutive
    /// up/down motions; -1 when unset (zathura's `curswant`).
    pub curswant: f32,
    /// `y` pressed without a selection, waiting for a motion/object.
    pub yank_pending: bool,
    pub yank_count: u32,
    /// Last f/F/t/T search for `;`/`,` repeats: (char, forward, till).
    pub find: Option<(char, bool, bool)>,
    /// Pending count prefix (None = no count typed).
    pub count: Option<u32>,
    /// `g` typed, waiting for the second `g`.
    pub pending_g: bool,
    /// f/F/t/T typed: (forward, till), waiting for the target character.
    pub pending_find: Option<(bool, bool)>,
    /// `i`/`a` typed: around flag, waiting for `w`/`W`/`p`/`s`/quote/bracket.
    pub pending_obj_around: Option<bool>,
    /// `m` (`Some(true)`) or `'` / `` ` `` (`Some(false)`) typed in visual mode,
    /// waiting for a register character `a..=z`.
    pub pending_mark: Option<bool>,
    /// Just-yanked range drawn briefly (zathura's yank flash), cleared on
    /// the next key.
    pub flash: Option<(VisualPos, VisualPos)>,
}

impl VisualState {
    pub fn new(buffer_id: crate::buffer::BufferId, pos: VisualPos, kind: VisualKind) -> Self {
        Self {
            buffer_id,
            cursor: pos,
            anchor: pos,
            kind,
            curswant: -1.0,
            yank_pending: false,
            yank_count: 0,
            find: None,
            count: None,
            pending_g: false,
            pending_find: None,
            pending_obj_around: None,
            pending_mark: None,
            flash: None,
        }
    }

    pub fn has_selection(&self) -> bool {
        self.kind != VisualKind::Caret
    }
}

fn line_key(text: &PageTextData, pos: usize) -> (u32, u32) {
    let c = &text.chars[pos];
    (c.block_idx, c.line_idx)
}

/// True when `pos` is the last character of its line (zathura: `'\n'` or n/a).
fn is_line_end(text: &PageTextData, pos: usize) -> bool {
    pos + 1 >= text.chars.len() || line_key(text, pos + 1) != line_key(text, pos)
}

/// Character classes as in vim: 0 blank, 1 punctuation, 2 word character.
pub(crate) fn char_class(text: &PageTextData, pos: usize, big: bool) -> i32 {
    let c = text.chars[pos].ch;
    if c.is_whitespace() {
        return 0;
    }
    if big || c.is_alphanumeric() || c == '_' {
        return 2;
    }
    1
}

fn line_start(text: &PageTextData, mut pos: usize) -> usize {
    while pos > 0 && line_key(text, pos - 1) == line_key(text, pos) {
        pos -= 1;
    }
    pos
}

fn line_last(text: &PageTextData, mut pos: usize) -> usize {
    while pos + 1 < text.chars.len() && line_key(text, pos + 1) == line_key(text, pos) {
        pos += 1;
    }
    pos
}

fn line_first_nonblank(text: &PageTextData, pos: usize) -> usize {
    let start = line_start(text, pos);
    let last = line_last(text, pos);
    for idx in start..=last {
        if char_class(text, idx, true) != 0 {
            return idx;
        }
    }
    last
}

fn text_last(text: &PageTextData) -> usize {
    text.chars.len() - 1
}

fn center_x(text: &PageTextData, pos: usize) -> f32 {
    let r = text.chars[pos].rect_norm;
    (r[0] + r[2]) / 2.0
}

fn line_closest(text: &PageTextData, start: usize, curswant: f32) -> usize {
    let last = line_last(text, start);
    let mut best = start;
    let mut best_dist = f32::INFINITY;
    for idx in start..=last {
        let r = text.chars[idx].rect_norm;
        if r[2] <= r[0] {
            continue;
        }
        let dist = (center_x(text, idx) - curswant).abs();
        if dist < best_dist {
            best = idx;
            best_dist = dist;
        }
    }
    best
}

fn line_vertical(text: &PageTextData, pos: usize, down: bool, curswant: f32) -> usize {
    let target = if down {
        let last = line_last(text, pos);
        if last + 1 >= text.chars.len() {
            return pos;
        }
        last + 1
    } else {
        let start = line_start(text, pos);
        if start == 0 {
            return pos;
        }
        line_start(text, start - 1)
    };
    line_closest(text, target, curswant)
}

fn word_forward(text: &PageTextData, pos: usize, big: bool) -> usize {
    let n = text.chars.len();
    let kind = char_class(text, pos, big);
    let mut idx = pos;
    if kind != 0 {
        // A line boundary acts as zathura's newline blank separator.
        while idx < n
            && line_key(text, idx) == line_key(text, pos)
            && char_class(text, idx, big) == kind
        {
            idx += 1;
        }
    }
    while idx < n && char_class(text, idx, big) == 0 {
        idx += 1;
    }
    if idx < n { idx } else { text_last(text) }
}

fn word_end(text: &PageTextData, pos: usize, big: bool) -> usize {
    let n = text.chars.len();
    let mut idx = pos + 1;
    while idx < n && char_class(text, idx, big) == 0 {
        idx += 1;
    }
    if idx >= n {
        return text_last(text);
    }
    let kind = char_class(text, idx, big);
    while idx + 1 < n
        && line_key(text, idx + 1) == line_key(text, idx)
        && char_class(text, idx + 1, big) == kind
    {
        idx += 1;
    }
    idx
}

fn word_backward(text: &PageTextData, pos: usize, big: bool) -> usize {
    if pos == 0 {
        return 0;
    }
    let mut idx = pos - 1;
    while idx > 0 && char_class(text, idx, big) == 0 {
        idx -= 1;
    }
    let kind = char_class(text, idx, big);
    while idx > 0
        && line_key(text, idx - 1) == line_key(text, idx)
        && char_class(text, idx - 1, big) == kind
    {
        idx -= 1;
    }
    idx
}

/// Apply one caret motion on a page. `curswant` carries the remembered
/// horizontal position across consecutive up/down motions.
pub fn visual_motion(
    text: &PageTextData,
    pos: usize,
    motion: VisualMotion,
    curswant: &mut f32,
) -> usize {
    if text.chars.is_empty() || pos >= text.chars.len() {
        tracing::trace!(
            len = text.chars.len(),
            pos,
            motion = ?motion,
            "visual_motion early return"
        );
        return pos;
    }
    if matches!(motion, VisualMotion::Up | VisualMotion::Down) {
        let want = if *curswant >= 0.0 {
            *curswant
        } else {
            center_x(text, pos)
        };
        *curswant = want;
        return line_vertical(text, pos, motion == VisualMotion::Down, want);
    }
    *curswant = -1.0;
    match motion {
        VisualMotion::Left => {
            if pos > 0 && line_key(text, pos - 1) == line_key(text, pos) {
                pos - 1
            } else {
                pos
            }
        }
        VisualMotion::Right => {
            if pos + 1 < text.chars.len() && !is_line_end(text, pos) {
                pos + 1
            } else {
                pos
            }
        }
        VisualMotion::WordForward => word_forward(text, pos, false),
        VisualMotion::WordBackward => word_backward(text, pos, false),
        VisualMotion::WordEnd => word_end(text, pos, false),
        VisualMotion::BigWordForward => word_forward(text, pos, true),
        VisualMotion::BigWordBackward => word_backward(text, pos, true),
        VisualMotion::BigWordEnd => word_end(text, pos, true),
        VisualMotion::LineStart => line_start(text, pos),
        VisualMotion::LineFirstNonBlank => line_first_nonblank(text, pos),
        VisualMotion::LineEnd => line_last(text, pos),
        VisualMotion::Top => line_first_nonblank(text, 0),
        VisualMotion::Bottom => line_first_nonblank(text, text_last(text)),
        VisualMotion::Up | VisualMotion::Down => pos,
    }
}

/// First/last character covered by a selection on one page.
pub fn visual_range(
    text: &PageTextData,
    kind: VisualKind,
    anchor: usize,
    cursor: usize,
) -> (usize, usize) {
    let (mut lo, mut hi) = (anchor.min(cursor), anchor.max(cursor));
    if kind == VisualKind::Caret {
        lo = cursor;
        hi = cursor;
    } else if kind == VisualKind::Line && !text.chars.is_empty() {
        let last = text.chars.len() - 1;
        lo = line_start(text, lo.min(last));
        hi = line_last(text, hi.min(last));
    }
    (lo, hi)
}

/// First/last character of `count` lines starting at `pos`'s line.
pub fn visual_lines(text: &PageTextData, pos: usize, count: u32) -> (usize, usize) {
    if text.chars.is_empty() || pos >= text.chars.len() {
        tracing::trace!(
            len = text.chars.len(),
            pos,
            count,
            "visual_lines early return"
        );
        return (pos, pos);
    }
    let mut last = line_last(text, pos);
    for _ in 1..count.max(1) {
        if last + 1 >= text.chars.len() {
            break;
        }
        last = line_last(text, last + 1);
    }
    (line_start(text, pos), last)
}

/// Vim `f`/`F`/`t`/`T`: find the count-th `c` on the caret's line.
pub fn visual_find(
    text: &PageTextData,
    pos: usize,
    c: char,
    forward: bool,
    till: bool,
    repeat: bool,
    count: u32,
) -> usize {
    if text.chars.is_empty() || pos >= text.chars.len() {
        tracing::trace!(
            len = text.chars.len(),
            pos,
            forward,
            till,
            "visual_find early return"
        );
        return pos;
    }
    let skip = if till && repeat { 1 } else { 0 };
    let want = count.max(1);
    let mut found = 0u32;
    if forward {
        let mut idx = pos + 1 + skip;
        while idx < text.chars.len() && line_key(text, idx) == line_key(text, pos) {
            if text.chars[idx].ch == c {
                found += 1;
                if found == want {
                    return if till { idx - 1 } else { idx };
                }
            }
            idx += 1;
        }
    } else if pos > skip {
        let mut idx = pos - 1 - skip;
        loop {
            if line_key(text, idx) != line_key(text, pos) {
                break;
            }
            if text.chars[idx].ch == c {
                found += 1;
                if found == want {
                    return if till { idx + 1 } else { idx };
                }
            }
            if idx == 0 {
                break;
            }
            idx -= 1;
        }
    }
    pos
}

fn same_word(text: &PageTextData, pos: usize, kind: i32, big: bool) -> bool {
    char_class(text, pos, big) == kind
}

/// Vim `iw`/`aw`/`iW`/`aW` text object around `pos`.
pub fn visual_word_object(
    text: &PageTextData,
    pos: usize,
    big: bool,
    around: bool,
    count: u32,
) -> (usize, usize) {
    if text.chars.is_empty() || pos >= text.chars.len() {
        tracing::trace!(
            len = text.chars.len(),
            pos,
            big,
            around,
            "visual_word_object early return"
        );
        return (pos, pos);
    }
    let key = line_key(text, pos);
    let kind = char_class(text, pos, big);
    let in_line = |idx: usize| line_key(text, idx) == key;
    let mut lo = pos;
    let mut hi = pos;
    while lo > 0 && in_line(lo - 1) && same_word(text, lo - 1, kind, big) {
        lo -= 1;
    }
    while hi + 1 < text.chars.len() && in_line(hi + 1) && same_word(text, hi + 1, kind, big) {
        hi += 1;
    }
    // Count N (2iw): extend forward over N-1 more words on this line.
    for _ in 1..count.max(1) {
        if hi + 1 >= text.chars.len() || !in_line(hi + 1) {
            break;
        }
        let mut n = hi + 1;
        if char_class(text, n, big) == 0 {
            while n + 1 < text.chars.len() && in_line(n + 1) && char_class(text, n + 1, big) == 0 {
                n += 1;
            }
            hi = n;
            if hi + 1 >= text.chars.len() || !in_line(hi + 1) {
                break;
            }
            n = hi + 1;
        }
        let next_kind = char_class(text, n, big);
        while n + 1 < text.chars.len() && in_line(n + 1) && same_word(text, n + 1, next_kind, big) {
            n += 1;
        }
        hi = n;
    }
    if around {
        if kind == 0 {
            if hi + 1 < text.chars.len() && in_line(hi + 1) {
                hi += 1;
                let next = char_class(text, hi, big);
                while hi + 1 < text.chars.len()
                    && in_line(hi + 1)
                    && same_word(text, hi + 1, next, big)
                {
                    hi += 1;
                }
            }
        } else {
            let mut end = hi;
            while end + 1 < text.chars.len() && in_line(end + 1) && same_word(text, end + 1, 0, big)
            {
                end += 1;
            }
            if end != hi {
                hi = end;
            } else {
                while lo > 0 && in_line(lo - 1) && same_word(text, lo - 1, 0, big) {
                    lo -= 1;
                }
            }
        }
    }
    (lo, hi)
}

pub fn visual_exclusive_end(text: &PageTextData, pos: usize) -> usize {
    if pos == 0 || text.chars.is_empty() {
        return 0;
    }
    if line_start(text, pos) == pos {
        line_last(text, line_start(text, pos - 1))
    } else {
        pos - 1
    }
}

/// Text range a yank operator takes for a motion from `origin` to `target`
/// (zathura `zathura_visual_operator_range`). `None` = motion took nothing.
pub fn visual_operator_range(
    text: &PageTextData,
    origin: usize,
    target: usize,
    range: OperatorRange,
) -> Option<(usize, usize)> {
    if text.chars.is_empty() {
        tracing::debug!(range = ?range, "visual_operator_range failed: empty page text");
        return None;
    }
    let (mut first, mut last) = (origin.min(target), origin.max(target));
    if last >= text.chars.len() {
        tracing::debug!(
            origin,
            target,
            len = text.chars.len(),
            range = ?range,
            "visual_operator_range failed: index out of bounds"
        );
        return None;
    }
    match range {
        OperatorRange::Linewise => {
            first = line_start(text, first);
            last = line_last(text, last);
            Some((first, last))
        }
        OperatorRange::Inclusive => Some((first, last)),
        OperatorRange::Exclusive => {
            if first == last {
                tracing::debug!(
                    origin,
                    target,
                    range = ?range,
                    "visual_operator_range failed: empty exclusive range"
                );
                return None;
            }
            last = visual_exclusive_end(text, last);
            (last >= first).then_some((first, last))
        }
    }
}

/// Caret entry position when a motion continues onto a new page.
/// Returns `None` when the motion has no position on this page.
pub fn visual_page_entry(
    text: &PageTextData,
    motion: VisualMotion,
    curswant: f32,
) -> Option<usize> {
    if text.chars.is_empty() {
        tracing::trace!(motion = ?motion, "visual_page_entry early return: empty page text");
        return None;
    }
    let n = text.chars.len();
    match motion {
        VisualMotion::Down => Some(line_closest(text, 0, curswant)),
        VisualMotion::Up => Some(line_closest(
            text,
            line_start(text, text_last(text)),
            curswant,
        )),
        VisualMotion::WordForward
        | VisualMotion::BigWordForward
        | VisualMotion::WordEnd
        | VisualMotion::BigWordEnd => {
            let big = matches!(
                motion,
                VisualMotion::BigWordForward | VisualMotion::BigWordEnd
            );
            let mut idx = 0;
            while idx < n && char_class(text, idx, big) == 0 {
                idx += 1;
            }
            if idx >= n {
                return None;
            }
            if matches!(motion, VisualMotion::WordEnd | VisualMotion::BigWordEnd) {
                let kind = char_class(text, idx, big);
                while idx + 1 < n
                    && line_key(text, idx + 1) == line_key(text, idx)
                    && char_class(text, idx + 1, big) == kind
                {
                    idx += 1;
                }
            }
            Some(idx)
        }
        VisualMotion::WordBackward | VisualMotion::BigWordBackward => {
            let big = motion == VisualMotion::BigWordBackward;
            let mut idx = n - 1;
            while idx > 0 && char_class(text, idx, big) == 0 {
                idx -= 1;
            }
            if char_class(text, idx, big) == 0 {
                return None;
            }
            let kind = char_class(text, idx, big);
            while idx > 0
                && line_key(text, idx - 1) == line_key(text, idx)
                && char_class(text, idx - 1, big) == kind
            {
                idx -= 1;
            }
            Some(idx)
        }
        _ => None,
    }
}

fn has_size(text: &PageTextData, pos: usize) -> bool {
    let r = text.chars[pos].rect_norm;
    r[2] > r[0] && r[3] > r[1]
}

/// Bounding box to draw the caret on a character (normalized page coords).
pub fn visual_caret_rect(text: &PageTextData, pos: usize) -> [f32; 4] {
    if text.chars.is_empty() {
        tracing::trace!(pos, "visual_caret_rect early return: empty page text");
        return [0.0, 0.0, 0.0, 0.0];
    }
    let pos = pos.min(text.chars.len() - 1);
    let rect = text.chars[pos].rect_norm;
    if has_size(text, pos) {
        return rect;
    }
    let n = text.chars.len();
    let mut prev = n;
    let mut idx = pos;
    while idx > 0 {
        if has_size(text, idx - 1) {
            prev = idx - 1;
            break;
        }
        idx -= 1;
    }
    let mut next = n;
    for i in pos + 1..n {
        if has_size(text, i) {
            next = i;
            break;
        }
    }
    if prev == n && next == n {
        return [rect[0], rect[1], rect[0] + 0.005, rect[1] + 0.01];
    }
    let ref_rect = text.chars[if prev != n { prev } else { next }].rect_norm;
    let height = ref_rect[3] - ref_rect[1];
    let width = height / 2.0;
    let (x1, y1) =
        if prev != n && next != n && text.chars[next].rect_norm[1] - ref_rect[3] >= height / 2.0 {
            let middle = (ref_rect[3] + text.chars[next].rect_norm[1]) / 2.0;
            (
                text.chars[line_start(text, next)].rect_norm[0],
                middle - height / 2.0,
            )
        } else if prev != n {
            (ref_rect[2], ref_rect[1])
        } else {
            (ref_rect[0] - width, ref_rect[1])
        };
    [x1, y1, x1 + width, y1 + height]
}

/// Closest character to a normalized page point: closest line first,
/// then closest character on it.
pub fn visual_index_at(text: &PageTextData, nx: f32, ny: f32) -> usize {
    if text.chars.is_empty() {
        tracing::trace!(nx, ny, "visual_index_at early return: empty page text");
        return 0;
    }
    let mut best_line_start = 0usize;
    let mut best_dy = f32::INFINITY;
    let mut best_dx = f32::INFINITY;
    let mut start = 0usize;
    while start < text.chars.len() {
        let last = line_last(text, start);
        let (mut x1, mut y1, mut x2, mut y2) = (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        );
        for idx in start..=last {
            if has_size(text, idx) {
                let r = text.chars[idx].rect_norm;
                x1 = x1.min(r[0]);
                y1 = y1.min(r[1]);
                x2 = x2.max(r[2]);
                y2 = y2.max(r[3]);
            }
        }
        if x1 <= x2 {
            let dy = if ny < y1 {
                y1 - ny
            } else if ny > y2 {
                ny - y2
            } else {
                0.0
            };
            let dx = if nx < x1 {
                x1 - nx
            } else if nx > x2 {
                nx - x2
            } else {
                0.0
            };
            if dy < best_dy || (dy == best_dy && dx < best_dx) {
                best_line_start = start;
                best_dy = dy;
                best_dx = dx;
            }
        }
        start = last + 1;
    }
    nearest_on_line(text, best_line_start, nx)
}

fn nearest_on_line(text: &PageTextData, start: usize, nx: f32) -> usize {
    let last = line_last(text, start);
    let mut best = start;
    let mut best_dx = f32::INFINITY;
    for idx in start..=last {
        if !has_size(text, idx) {
            continue;
        }
        let r = text.chars[idx].rect_norm;
        let dx = if nx < r[0] {
            r[0] - nx
        } else if nx > r[2] {
            nx - r[2]
        } else {
            0.0
        };
        if dx < best_dx {
            best = idx;
            best_dx = dx;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::TextCharBox;

    fn text_of(lines: &[&str]) -> PageTextData {
        let mut chars = Vec::new();
        for (li, line) in lines.iter().enumerate() {
            for (ci, ch) in line.chars().enumerate() {
                let x0 = ci as f32 * 0.1;
                chars.push(TextCharBox {
                    ch,
                    rect_norm: [x0, li as f32 * 0.1, x0 + 0.1, li as f32 * 0.1 + 0.1],
                    block_idx: 0,
                    line_idx: li as u32,
                });
            }
        }
        PageTextData { chars }
    }

    fn txt(t: &PageTextData, range: (usize, usize)) -> String {
        t.chars[range.0..=range.1].iter().map(|c| c.ch).collect()
    }

    #[test]
    fn word_motions_match_vim() {
        let t = text_of(&["foo bar baz", "qux  end"]);
        let mut curswant = -1.0f32;
        assert_eq!(
            visual_motion(&t, 0, VisualMotion::WordForward, &mut curswant),
            4
        );
        assert_eq!(
            visual_motion(&t, 0, VisualMotion::WordEnd, &mut curswant),
            2
        );
        assert_eq!(
            visual_motion(&t, 4, VisualMotion::WordBackward, &mut curswant),
            0
        );
        assert_eq!(
            visual_motion(&t, 0, VisualMotion::BigWordForward, &mut curswant),
            4
        );
        // w crosses the line boundary to the next line's first word.
        assert_eq!(
            visual_motion(&t, 8, VisualMotion::WordForward, &mut curswant),
            11
        );
    }

    #[test]
    fn line_motions_and_vertical() {
        let t = text_of(&["abcd", "xy", "longer line"]);
        let mut curswant = -1.0f32;
        assert_eq!(
            visual_motion(&t, 2, VisualMotion::LineStart, &mut curswant),
            0
        );
        assert_eq!(
            visual_motion(&t, 2, VisualMotion::LineEnd, &mut curswant),
            3
        );
        // j keeps the horizontal position (curswant), k returns.
        let down = visual_motion(&t, 2, VisualMotion::Down, &mut curswant);
        assert_eq!(down, 5); // closest to x of idx2 on line "xy" is its last char
        let up = visual_motion(&t, down, VisualMotion::Up, &mut curswant);
        assert_eq!(up, 2);
        // l does not cross the line end.
        assert_eq!(visual_motion(&t, 3, VisualMotion::Right, &mut curswant), 3);
        assert_eq!(visual_motion(&t, 4, VisualMotion::Left, &mut curswant), 4);
    }

    #[test]
    fn find_and_word_objects() {
        let t = text_of(&["foo bar foo"]);
        let mut curswant = -1.0f32;
        let _ = &mut curswant;
        assert_eq!(visual_find(&t, 0, 'b', true, false, false, 1), 4);
        assert_eq!(visual_find(&t, 0, 'o', true, true, false, 1), 0);
        assert_eq!(visual_find(&t, 8, 'o', false, false, false, 1), 2);
        let (a, b) = visual_word_object(&t, 5, false, false, 1);
        assert_eq!(txt(&t, (a, b)), "bar");
        let (a, b) = visual_word_object(&t, 5, false, true, 1);
        assert_eq!(txt(&t, (a, b)), "bar ");
        let (a, b) = visual_word_object(&t, 3, false, false, 1);
        assert_eq!(txt(&t, (a, b)), " ");
    }

    #[test]
    fn operator_ranges() {
        let t = text_of(&["foo bar", "baz"]);
        // yw from 0: exclusive to start of "bar" -> "foo"
        let r = visual_operator_range(&t, 0, 4, OperatorRange::Exclusive).unwrap();
        assert_eq!(txt(&t, r), "foo ");
        // ye from 0: inclusive to end of "foo"
        let r = visual_operator_range(&t, 0, 2, OperatorRange::Inclusive).unwrap();
        assert_eq!(txt(&t, r), "foo");
        // yj from line 0: linewise whole lines 0..=1 taken from origin line
        let r = visual_operator_range(&t, 1, 8, OperatorRange::Linewise).unwrap();
        assert_eq!(r, (0, 9));
        // exclusive motion that does not move takes nothing
        assert!(visual_operator_range(&t, 3, 3, OperatorRange::Exclusive).is_none());
        // exclusive ending at line start takes previous line to its end
        let r = visual_operator_range(&t, 5, 7, OperatorRange::Exclusive).unwrap();
        assert_eq!(txt(&t, r), "ar");
    }

    #[test]
    fn ranges_and_page_entry() {
        let t = text_of(&["ab cd", "ef"]);
        assert_eq!(visual_range(&t, VisualKind::Line, 4, 0), (0, 4));
        assert_eq!(visual_range(&t, VisualKind::Caret, 4, 2), (2, 2));
        assert_eq!(visual_lines(&t, 1, 2), (0, 6));
        // entering a page going down lands on the first word-ish char
        assert_eq!(
            visual_page_entry(&t, VisualMotion::WordForward, -1.0),
            Some(0)
        );
        assert_eq!(
            visual_page_entry(&t, VisualMotion::WordBackward, -1.0),
            Some(5)
        );
        assert_eq!(visual_page_entry(&t, VisualMotion::Left, -1.0), None);
    }

    #[test]
    fn caret_rect_and_index_at() {
        let t = text_of(&["ab", "cde"]);
        assert_eq!(visual_caret_rect(&t, 1), [0.1, 0.0, 0.2, 0.1]);
        assert_eq!(visual_index_at(&t, 0.95, 0.05), 1);
        assert_eq!(visual_index_at(&t, 0.05, 0.15), 2);
    }
}
