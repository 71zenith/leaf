use super::*;

impl AppState {
    pub fn dict_underline_rects_for_page(&self, pane_id: PaneId, page_idx: u32) -> Vec<[f32; 4]> {
        let Some(f) = &self.float else {
            return Vec::new();
        };
        if f.pane_id != pane_id {
            return Vec::new();
        }
        let FloatPayload::Dictionary {
            page_underline_rects,
            ..
        } = &f.payload
        else {
            return Vec::new();
        };
        page_underline_rects
            .iter()
            .filter_map(|&(pg, r)| (pg == page_idx).then_some(r))
            .collect()
    }

    pub(super) fn dict_modifier_matches(&self, mods: (bool, bool, bool)) -> bool {
        match self.config.raw.dict.scan_modifier {
            DictScanModifier::Shift => mods.0,
            DictScanModifier::Alt => mods.1,
            DictScanModifier::Ctrl => mods.2,
            DictScanModifier::None => true,
        }
    }

    pub(super) fn build_scan_window_from_page(
        page_text: &PageTextData,
        hit_idx: usize,
        context_lines: usize,
    ) -> Option<(ScanWindow, Vec<Option<usize>>, std::ops::Range<usize>)> {
        let center = page_text.chars.get(hit_idx)?;
        let cur_line = (center.block_idx, center.line_idx);

        // Include previous line (for hyphen wrap), current line, and next line.
        let mut cur_start = hit_idx;
        while cur_start > 0 {
            let prev = &page_text.chars[cur_start - 1];
            if (prev.block_idx, prev.line_idx) == cur_line {
                cur_start -= 1;
            } else {
                break;
            }
        }
        let mut window_start = cur_start;
        for _ in 0..context_lines {
            if window_start == 0 {
                break;
            }
            let prev_line = (
                page_text.chars[window_start - 1].block_idx,
                page_text.chars[window_start - 1].line_idx,
            );
            while window_start > 0 {
                let prev_char = &page_text.chars[window_start - 1];
                if (prev_char.block_idx, prev_char.line_idx) == prev_line {
                    window_start -= 1;
                } else {
                    break;
                }
            }
        }

        let mut cur_end = hit_idx + 1;
        while cur_end < page_text.chars.len() {
            let next = &page_text.chars[cur_end];
            if (next.block_idx, next.line_idx) == cur_line {
                cur_end += 1;
            } else {
                break;
            }
        }
        let mut window_end = cur_end;
        for _ in 0..context_lines {
            if window_end >= page_text.chars.len() {
                break;
            }
            let next_line = (
                page_text.chars[window_end].block_idx,
                page_text.chars[window_end].line_idx,
            );
            while window_end < page_text.chars.len() {
                let next_char = &page_text.chars[window_end];
                if (next_char.block_idx, next_char.line_idx) == next_line {
                    window_end += 1;
                } else {
                    break;
                }
            }
        }

        let mut text = String::with_capacity(window_end.saturating_sub(window_start) + 4);
        let mut char_to_page_text: Vec<Option<usize>> =
            Vec::with_capacity(window_end - window_start + 4);
        let mut prev_line_key: Option<(u32, u32)> = None;
        let mut target_char_idx = 0usize;

        for (page_text_idx, page_char) in page_text
            .chars
            .iter()
            .enumerate()
            .take(window_end)
            .skip(window_start)
        {
            let line_key = (page_char.block_idx, page_char.line_idx);
            if let Some(prev) = prev_line_key
                && prev != line_key
            {
                text.push('\n');
                char_to_page_text.push(None);
            }
            prev_line_key = Some(line_key);
            if page_text_idx == hit_idx {
                target_char_idx = char_to_page_text.len();
            }
            text.push(page_char.ch);
            char_to_page_text.push(Some(page_text_idx));
        }

        let span = word_span_at_char(&text, target_char_idx)?;
        let page_text_indices: Vec<usize> = span
            .clone()
            .filter_map(|ci| char_to_page_text.get(ci).and_then(|o| *o))
            .collect();
        let span_start = *page_text_indices.first()?;
        let span_end = *page_text_indices.last()? + 1;
        Some((
            ScanWindow {
                text,
                target_char_idx,
            },
            char_to_page_text,
            span_start..span_end,
        ))
    }

    pub(super) fn try_dict_hover_scan(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
        mods: (bool, bool, bool),
        effects: &mut Vec<EngineEffect>,
    ) {
        if !self.config.raw.dict.enabled {
            return;
        }
        let dismiss_dict_hover = |engine: &mut Self, effs: &mut Vec<EngineEffect>| {
            engine.last_dict_scan = None;
            if let Some(f) = &mut engine.float
                && f.tier == FloatTier::Hover
                && matches!(f.payload, FloatPayload::Dictionary { .. })
                && f.pointer_over_link
            {
                f.pointer_over_link = false;
                if !f.pointer_over_card {
                    engine.hover_grace_seq += 1;
                    f.hover_seq = engine.hover_grace_seq;
                    effs.push(EngineEffect::StartHoverGraceTimer(f.hover_seq));
                }
            }
        };

        if !self.dict_modifier_matches(mods) {
            dismiss_dict_hover(self, effects);
            return;
        }
        // A focused float is never demoted or replaced by a hover scan.
        if self
            .float
            .as_ref()
            .is_some_and(|f| f.tier == FloatTier::Focused)
        {
            return;
        }
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return;
        };
        let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos) else {
            dismiss_dict_hover(self, effects);
            return;
        };
        let buffer_id = page_key.version.buffer_id;
        let page_idx = page_key.page;

        // Cache the text layer first so the `&mut self` borrow is released before lookup.
        let scan_context = crate::config::constants::DICT_SCAN_CONTEXT_LINES;
        let hit_data = {
            let Some(page_text) = self.ensure_page_text(buffer_id, page_idx) else {
                dismiss_dict_hover(self, effects);
                return;
            };
            let Some(hit_idx) = hit_test_char(page_text, nx, ny) else {
                dismiss_dict_hover(self, effects);
                return;
            };
            let hit_rect = page_text.chars[hit_idx].rect_norm;
            if nx < hit_rect[0] - 0.02
                || nx > hit_rect[2] + 0.02
                || ny < hit_rect[1] - 0.015
                || ny > hit_rect[3] + 0.015
            {
                dismiss_dict_hover(self, effects);
                return;
            }
            Self::build_scan_window_from_page(page_text, hit_idx, scan_context)
        };

        let Some((window, char_to_page_text, page_span)) = hit_data else {
            dismiss_dict_hover(self, effects);
            return;
        };

        let same_span = self.last_dict_scan.as_ref()
            == Some(&(buffer_id, page_idx, page_span.clone()))
            && self
                .float
                .as_ref()
                .is_some_and(|f| matches!(f.payload, FloatPayload::Dictionary { .. }));
        if same_span {
            if let Some(f) = &mut self.float {
                f.pointer_over_link = true;
                self.hover_grace_seq += 1;
                f.hover_seq = self.hover_grace_seq;
            }
            return;
        }

        self.last_dict_scan = Some((buffer_id, page_idx, page_span));
        let max_words = self.config.raw.dict.max_phrase_words;
        if self.dict_reader.is_none() {
            tracing::debug!("dict lookup skipped: no dictionaries installed");
            self.push_toast(
                NotifySeverity::Info,
                "No dictionaries installed",
                "Run :dict.download en or :dict.download jp",
            );
            return;
        }
        let lookup = self
            .dict_reader
            .as_ref()
            .and_then(|r| r.lookup_scan(&window, max_words));

        let Some(result) = lookup else {
            dismiss_dict_hover(self, effects);
            return;
        };

        let underline_rects = if let Some(page_text) = self.text_cache.get(&page_key) {
            let chars_iter = result
                .matched_char_ranges
                .iter()
                .flat_map(|r| r.clone())
                .filter_map(|ci| char_to_page_text.get(ci).and_then(|o| *o))
                .filter_map(|pi| page_text.chars.get(pi));
            merge_line_union_rects(chars_iter)
        } else {
            Vec::new()
        };

        let anchor_pane_rect = underline_rects
            .first()
            .and_then(|&r| self.page_norm_rect_to_pane(pane_id, page_idx, r))
            .unwrap_or([
                pane_pos.0,
                pane_pos.1,
                crate::config::constants::FLOAT_DICT_ANCHOR_WIDTH,
                crate::config::constants::FLOAT_DICT_ANCHOR_HEIGHT,
            ]);
        let page_underline_rects = underline_rects.into_iter().map(|r| (page_idx, r)).collect();

        self.hover_grace_seq += 1;
        let seq = self.hover_grace_seq;
        self.float = Some(FloatSurfaceState {
            pane_id,
            tier: FloatTier::Hover,
            anchor_pane_rect,
            preferred_w: crate::config::constants::DICT_FLOAT_MAX_WIDTH,
            preferred_h: crate::config::constants::DICT_FLOAT_MAX_HEIGHT,
            hover_seq: seq,
            pointer_over_link: true,
            pointer_over_card: false,
            payload: FloatPayload::Dictionary {
                result,
                scroll_line: 0,
                active_entry: 0,
                page_underline_rects,
            },
        });
    }

    /// Wrap columns for dictionary float lines, matching the renderer's geometry so
    /// scroll limits and entry starts agree; a mismatch makes the card bottom unreachable.
    pub(super) fn dict_wrap_cols_for_float(&self, f: &FloatSurfaceState) -> usize {
        let (viewport_w, viewport_h) = self
            .layout
            .pane_by_id(f.pane_id)
            .map(|p| p.last_viewport)
            .unwrap_or((
                crate::config::constants::FALLBACK_VIEWPORT_WIDTH,
                crate::config::constants::FALLBACK_VIEWPORT_HEIGHT,
            ));
        let card_w = f.compute_rect_in_pane(viewport_w, viewport_h)[2];
        let content_w = (card_w - 2.0 - 28.0).max(40.0);
        let advance = (self.config.raw.theme.font_sizes.overlay * 0.62).max(4.0);
        (content_w / advance).floor().max(20.0) as usize
    }

    fn install_dict_float(
        &mut self,
        pane_id: PaneId,
        anchor_pane_rect: [f32; 4],
        result: crate::dict::lookup::LookupResult,
        page_underline_rects: Vec<(u32, [f32; 4])>,
    ) {
        self.float = Some(FloatSurfaceState {
            pane_id,
            tier: FloatTier::Focused,
            anchor_pane_rect,
            preferred_w: crate::config::constants::DICT_FLOAT_MAX_WIDTH,
            preferred_h: crate::config::constants::DICT_FLOAT_MAX_HEIGHT,
            hover_seq: self.hover_grace_seq,
            pointer_over_link: false,
            pointer_over_card: false,
            payload: FloatPayload::Dictionary {
                result,
                scroll_line: 0,
                active_entry: 0,
                page_underline_rects,
            },
        });
    }

    /// Fallback anchor when there is no page rect: 240 wide, centred, at 35% of pane height.
    fn dict_float_anchor(viewport_w: f32, viewport_h: f32) -> [f32; 4] {
        [viewport_w * 0.5 - 120.0, viewport_h * 0.35, 240.0, 20.0]
    }

    pub(super) fn lookup_selection_dict(&mut self) {
        let Some(sel) = self.selection.clone() else {
            if let Some(active) = self.active_selection() {
                self.lookup_manual_dict(&active.text);
                return;
            }
            self.push_toast(
                NotifySeverity::Warn,
                "No selection",
                "Select text or use :dict <term>",
            );
            return;
        };
        let pane_id = self.active_pane().id;
        let extracted = {
            let sel_text = self.selection_yank_text(&sel).unwrap_or_default();
            // Selection start is the smaller (page, idx) endpoint: anchor/head may be
            // reversed, and char indices are per page.
            let (start_page, start_idx) =
                if (sel.anchor_page, sel.anchor_idx) <= (sel.head_page, sel.head_idx) {
                    (sel.anchor_page, sel.anchor_idx)
                } else {
                    (sel.head_page, sel.head_idx)
                };
            let Some(page_text) = self
                .ensure_page_text(sel.version.buffer_id, start_page)
                .cloned()
            else {
                return;
            };
            let mut page_underline_rects: Vec<(u32, [f32; 4])> = Vec::new();
            let ((lo_p, _), (hi_p, _)) = sel.ordered();
            for page in lo_p..=hi_p {
                let Some(text) = self.ensure_page_text_arc(sel.version.buffer_id, page) else {
                    continue;
                };
                for r in sel.line_rects(page, &text) {
                    page_underline_rects.push((page, r));
                }
            }
            let scan_res = Self::build_scan_window_from_page(
                &page_text,
                start_idx,
                crate::config::constants::DICT_SCAN_CONTEXT_LINES,
            )
            .map(|(w, _, _)| w);
            (sel_text, page_underline_rects, scan_res)
        };
        let (sel_text, page_underline_rects, scan_win) = extracted;
        let anchor_pane_rect = page_underline_rects
            .first()
            .and_then(|&(pg, r)| self.page_norm_rect_to_pane(pane_id, pg, r))
            .unwrap_or_else(|| {
                let (viewport_w, viewport_h) = self.active_pane().last_viewport;
                Self::dict_float_anchor(viewport_w, viewport_h)
            });
        self.dict_lookup_and_install(
            sel_text,
            scan_win,
            page_underline_rects,
            anchor_pane_rect,
            pane_id,
        );
    }

    /// Shared lookup+install tail for selection/visual dictionary.
    fn dict_lookup_and_install(
        &mut self,
        text: String,
        scan_win: Option<crate::dict::lookup::ScanWindow>,
        rects: Vec<(u32, [f32; 4])>,
        anchor_pane_rect: [f32; 4],
        pane_id: PaneId,
    ) {
        let max_words = self.config.raw.dict.max_phrase_words;
        let Some(reader) = &self.dict_reader else {
            self.push_toast(
                NotifySeverity::Warn,
                "No dictionaries installed",
                "Import a Yomitan v3 .zip with :dict.import <path>",
            );
            return;
        };
        let result = if text.split_whitespace().count() <= 1
            && let Some(win) = scan_win.as_ref()
        {
            reader
                .lookup_scan(win, max_words)
                .or_else(|| reader.lookup_term(&text))
        } else {
            reader.lookup_term(&text)
        };
        let Some(result) = result else {
            tracing::debug!(
                term_len = text.len(),
                "dictionary lookup returned no definition"
            );
            self.push_toast(
                NotifySeverity::Info,
                "No definition found",
                text.trim().to_owned(),
            );
            return;
        };
        self.install_dict_float(pane_id, anchor_pane_rect, result, rects);
    }

    /// `K` in visual mode: look up the selection (or the word under the caret
    /// in Caret kind).
    pub(super) fn lookup_visual_dict(&mut self) {
        self.clear_visual_pendings();
        let Some(vis) = self.visual.clone() else {
            return;
        };
        let buffer_id = vis.buffer_id;
        let pane_id = self.active_pane().id;
        let (first, last) = if vis.kind == crate::pane::visual::VisualKind::Caret {
            let Some(text) = self.ensure_page_text_arc(buffer_id, vis.cursor.page) else {
                return;
            };
            if text.chars.is_empty() {
                return;
            }
            let idx = vis.cursor.idx.min(text.chars.len() - 1);
            let (a, b) = word_bounds_around(&text, idx);
            (
                crate::pane::visual::VisualPos {
                    page: vis.cursor.page,
                    idx: a,
                },
                crate::pane::visual::VisualPos {
                    page: vis.cursor.page,
                    idx: b,
                },
            )
        } else {
            Self::visual_selection_bounds(&vis)
        };
        let mut parts: Vec<String> = Vec::new();
        let mut rects: Vec<(u32, [f32; 4])> = Vec::new();
        let mut scan_win: Option<crate::dict::lookup::ScanWindow> = None;
        for page in first.page..=last.page {
            let Some(text) = self.ensure_page_text_arc(buffer_id, page) else {
                continue;
            };
            if text.chars.is_empty() {
                continue;
            }
            let mut lo = if page == first.page { first.idx } else { 0 };
            let mut hi = if page == last.page {
                last.idx.min(text.chars.len() - 1)
            } else {
                text.chars.len() - 1
            };
            if vis.kind == crate::pane::visual::VisualKind::Line {
                let (l, r) = crate::pane::visual::visual_range(
                    &text,
                    crate::pane::visual::VisualKind::Line,
                    lo,
                    hi,
                );
                lo = l;
                hi = r;
            }
            if lo <= hi {
                let seg = crate::text::normalize_selected_text(&text.chars[lo..=hi]);
                if !seg.is_empty() {
                    parts.push(seg);
                }
            }
            if page == first.page {
                scan_win = Self::build_scan_window_from_page(
                    &text,
                    lo,
                    crate::config::constants::DICT_SCAN_CONTEXT_LINES,
                )
                .map(|(w, _, _)| w);
            }
            for r in self.visual_page_rects(buffer_id, page).0 {
                rects.push((page, r));
            }
        }
        let text = parts.join(" ");
        if text.trim().is_empty() {
            return;
        }
        let anchor_pane_rect = rects
            .first()
            .and_then(|&(pg, r)| self.page_norm_rect_to_pane(pane_id, pg, r))
            .unwrap_or_else(|| {
                let (viewport_w, viewport_h) = self.active_pane().last_viewport;
                Self::dict_float_anchor(viewport_w, viewport_h)
            });
        self.dict_lookup_and_install(text, scan_win, rects, anchor_pane_rect, pane_id);
    }

    /// Activate a dictionary entry: set it active, scroll it into view, and promote
    /// to focused.
    pub fn activate_dict_entry(&mut self, idx: usize) {
        let wrap_cols = match &self.float {
            Some(f) => self.dict_wrap_cols_for_float(f),
            None => return,
        };
        let Some(f) = &mut self.float else {
            return;
        };
        let FloatPayload::Dictionary {
            result,
            scroll_line,
            active_entry,
            ..
        } = &mut f.payload
        else {
            return;
        };
        if idx >= result.entries.len() {
            return;
        }
        *active_entry = idx;
        f.tier = FloatTier::Focused;
        let (lines, starts) = crate::float::build_dict_render_lines(result, wrap_cols);
        let max_scroll = lines
            .len()
            .saturating_sub(crate::float::FLOAT_VISIBLE_DICT_LINES);
        *scroll_line = starts.get(idx).copied().unwrap_or(0).min(max_scroll);
    }

    pub(super) fn lookup_manual_dict(&mut self, term: &str) {
        let trimmed = term.trim();
        if trimmed.is_empty() {
            self.push_toast(
                NotifySeverity::Warn,
                "Usage: :dict <term>",
                "Enter a word or phrase",
            );
            return;
        }
        let Some(reader) = &self.dict_reader else {
            self.push_toast(
                NotifySeverity::Warn,
                "No dictionaries installed",
                "Import a Yomitan v3 .zip with :dict.import <path>",
            );
            return;
        };
        let Some(result) = reader.lookup_term(trimmed) else {
            self.push_toast(
                NotifySeverity::Info,
                "No definition found",
                trimmed.to_owned(),
            );
            return;
        };
        let pane = self.active_pane();
        let pane_id = pane.id;
        let (viewport_w, viewport_h) = pane.last_viewport;
        let float_width = crate::config::constants::DICT_FLOAT_MAX_WIDTH;
        let float_height = crate::config::constants::DICT_FLOAT_MAX_HEIGHT;
        // A manual lookup is not the hover-scanned span: clear the scan marker or a
        // later hover of the old word would treat this float as that word's card.
        self.last_dict_scan = None;
        self.install_dict_float(
            pane_id,
            [
                (viewport_w - float_width).max(16.0) * 0.5,
                (viewport_h - float_height).max(16.0) * 0.35,
                float_width,
                0.0,
            ],
            result,
            Vec::new(),
        );
    }

    pub(super) fn import_dict_async(&mut self, raw_path: &str) {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            self.push_toast(
                NotifySeverity::Warn,
                "Usage: :dict.import <path>",
                "Supply a Yomitan v3 .zip file or folder",
            );
            return;
        }
        let path = expand_tilde(Path::new(trimmed));
        let db_path = self.xdg.dicts_db();
        tracing::info!(path = %path.display(), db = %db_path.display(), "starting async dictionary import");
        let tx = self.worker_events_tx.clone();
        self.push_toast(
            NotifySeverity::Info,
            "Importing dictionary…",
            path.display().to_string(),
        );
        crate::render::pool::spawn_named("leaf-dict-import", move || {
            let results = import_yomitan_path(&db_path, &path);
            crate::render::pool::send_event(&tx, WorkerEvent::DictImportFinished { results });
        });
    }

    /// Reopen the dictionary reader after a DB change (import, toggle, remove, priority).
    pub(super) fn reopen_dict_reader(&mut self) {
        self.dict_reader = DictReader::open_readonly(&self.xdg.dicts_db());
        tracing::debug!(
            available = self.dict_reader.is_some(),
            "reopened dictionary reader"
        );
    }

    pub(super) fn cmd_toggle_dict(&mut self, title: &str) {
        let t = title.trim();
        if t.is_empty() {
            self.push_toast(NotifySeverity::Warn, "Usage: :dict.toggle <title>", "");
            return;
        }
        let db = self.xdg.dicts_db();
        match toggle_dictionary(&db, t) {
            Ok(enabled) => {
                tracing::info!(title = t, enabled, "toggled dictionary");
                self.reopen_dict_reader();
                self.push_toast(
                    NotifySeverity::Ok,
                    "Dictionary updated",
                    format!("\"{t}\" {}", if enabled { "enabled" } else { "disabled" }),
                );
            }
            Err(err) => {
                tracing::warn!(title = t, %err, "failed to toggle dictionary");
                self.push_toast(NotifySeverity::Error, "Toggle failed", err);
            }
        }
    }

    pub(super) fn cmd_remove_dict(&mut self, title: &str) {
        let t = title.trim();
        if t.is_empty() {
            self.push_toast(NotifySeverity::Warn, "Usage: :dict.remove <title>", "");
            return;
        }
        let db = self.xdg.dicts_db();
        match remove_dictionary(&db, t) {
            Ok(()) => {
                tracing::info!(title = t, "removed dictionary");
                self.reopen_dict_reader();
                self.push_toast(NotifySeverity::Ok, "Dictionary removed", t.to_owned());
            }
            Err(err) => {
                tracing::warn!(title = t, %err, "failed to remove dictionary");
                self.push_toast(NotifySeverity::Error, "Remove failed", err);
            }
        }
    }

    pub(super) fn cmd_priority_dict(&mut self, args: &[String]) {
        if args.len() < 2 {
            self.push_toast(
                NotifySeverity::Warn,
                "Usage: :dict.priority <title> <num>",
                "",
            );
            return;
        }
        let Some(prio) = args.last().and_then(|s| s.parse::<i64>().ok()) else {
            self.push_toast(
                NotifySeverity::Warn,
                "Invalid priority",
                "Expected integer priority after title",
            );
            return;
        };
        let title = args[..args.len() - 1].join(" ");
        let db = self.xdg.dicts_db();
        match set_dictionary_priority(&db, &title, prio) {
            Ok(()) => {
                tracing::info!(title = %title, priority = prio, "updated dictionary priority");
                self.reopen_dict_reader();
                self.push_toast(
                    NotifySeverity::Ok,
                    "Priority updated",
                    format!("\"{title}\" priority set to {prio}"),
                );
            }
            Err(err) => {
                tracing::warn!(title = %title, priority = prio, %err, "failed to update dictionary priority");
                self.push_toast(NotifySeverity::Error, "Priority update failed", err);
            }
        }
    }

    /// Enter region-select to OCR a cropped area and feed the text into the
    /// dictionary lookup card.
    pub fn enter_dict_ocr_region(&mut self) {
        let pipe_name = self.config.raw.dict.ocr_pipe.trim().to_owned();
        if !self.config.raw.pipes.contains_key(&pipe_name) && pipe_name != "ocr" {
            self.push_toast(
                NotifySeverity::Warn,
                "OCR pipe not configured",
                format!("Configure [pipes.{pipe_name}] in config.toml first"),
            );
            return;
        }
        self.region_output_override = Some("dict".to_owned());
        self.enter_region_select(Some(pipe_name));
        self.push_toast(
            NotifySeverity::Info,
            "OCR -> Dictionary",
            "Drag a box around text to recognize and look up",
        );
    }

    /// Look up recognized text (e.g. from OCR) in imported dictionaries and show
    /// the result as a focused Dictionary float.
    pub fn lookup_text_in_dict(&mut self, raw: &str) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            self.push_toast(
                NotifySeverity::Warn,
                "OCR returned no text",
                "Try selecting a tighter region around the text",
            );
            return;
        }
        let max_words = self.config.raw.dict.max_phrase_words;
        let window = crate::dict::lookup::ScanWindow {
            text: trimmed.to_owned(),
            target_char_idx: 0,
        };
        if self.dict_reader.is_none() {
            tracing::debug!("dict lookup skipped: no dictionaries installed");
            self.push_toast(
                NotifySeverity::Info,
                "No dictionaries installed",
                "Run :dict.download en or :dict.download jp",
            );
            return;
        }
        let lookup = self
            .dict_reader
            .as_ref()
            .and_then(|r| r.lookup_scan(&window, max_words));
        let Some(result) = lookup else {
            self.push_toast(
                NotifySeverity::Info,
                "No dictionary entry",
                trimmed.chars().take(60).collect::<String>(),
            );
            return;
        };
        let pane_id = self.active_pane().id;
        let (vw, vh) = self.active_pane().last_viewport;
        self.float = Some(FloatSurfaceState {
            tier: FloatTier::Focused,
            pane_id,
            anchor_pane_rect: [vw * 0.5, vh * 0.3, 1.0, 1.0],
            preferred_w: 440.0,
            preferred_h: 360.0,
            pointer_over_card: false,
            pointer_over_link: false,
            hover_seq: self.hover_grace_seq,
            payload: FloatPayload::Dictionary {
                result,
                scroll_line: 0,
                active_entry: 0,
                page_underline_rects: Vec::new(),
            },
        });
    }
}
