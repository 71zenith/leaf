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
        pt: &PageTextData,
        hit_idx: usize,
    ) -> Option<(ScanWindow, Vec<Option<usize>>, std::ops::Range<usize>)> {
        let center = pt.chars.get(hit_idx)?;
        let cur_line = (center.block_idx, center.line_idx);

        // Include previous line (for hyphen wrap), current line, and next line.
        let mut cur_start = hit_idx;
        while cur_start > 0 {
            let prev = &pt.chars[cur_start - 1];
            if (prev.block_idx, prev.line_idx) == cur_line {
                cur_start -= 1;
            } else {
                break;
            }
        }
        let mut win_start = cur_start;
        if win_start > 0 {
            let prev_line = (
                pt.chars[win_start - 1].block_idx,
                pt.chars[win_start - 1].line_idx,
            );
            while win_start > 0 {
                let p = &pt.chars[win_start - 1];
                if (p.block_idx, p.line_idx) == prev_line {
                    win_start -= 1;
                } else {
                    break;
                }
            }
        }

        let mut cur_end = hit_idx + 1;
        while cur_end < pt.chars.len() {
            let next = &pt.chars[cur_end];
            if (next.block_idx, next.line_idx) == cur_line {
                cur_end += 1;
            } else {
                break;
            }
        }
        let mut win_end = cur_end;
        if win_end < pt.chars.len() {
            let next_line = (pt.chars[win_end].block_idx, pt.chars[win_end].line_idx);
            while win_end < pt.chars.len() {
                let p = &pt.chars[win_end];
                if (p.block_idx, p.line_idx) == next_line {
                    win_end += 1;
                } else {
                    break;
                }
            }
        }

        let mut text = String::with_capacity(win_end.saturating_sub(win_start) + 4);
        let mut char_to_pt: Vec<Option<usize>> = Vec::with_capacity(win_end - win_start + 4);
        let mut prev_lk: Option<(usize, usize)> = None;
        let mut target_char_idx = 0usize;

        for (pt_i, ch_box) in pt.chars.iter().enumerate().take(win_end).skip(win_start) {
            let lk = (ch_box.block_idx, ch_box.line_idx);
            if let Some(prev) = prev_lk
                && prev != lk
            {
                text.push('\n');
                char_to_pt.push(None);
            }
            prev_lk = Some(lk);
            if pt_i == hit_idx {
                target_char_idx = char_to_pt.len();
            }
            text.push(ch_box.ch);
            char_to_pt.push(Some(pt_i));
        }

        let span = word_span_at_char(&text, target_char_idx)?;
        let pt_indices: Vec<usize> = span
            .clone()
            .filter_map(|ci| char_to_pt.get(ci).and_then(|o| *o))
            .collect();
        let pt_start = *pt_indices.first()?;
        let pt_end = *pt_indices.last()? + 1;
        Some((
            ScanWindow {
                text,
                target_char_idx,
            },
            char_to_pt,
            pt_start..pt_end,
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
                && f.tier == FloatTier::Tier1Hover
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
        // A focused (Tier3) float — dictionary or otherwise — is never
        // demoted/replaced by a hover scan.
        if self
            .float
            .as_ref()
            .is_some_and(|f| f.tier == FloatTier::Tier3Focused)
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
        let bid = page_key.version.buffer_id;
        let page_idx = page_key.page;

        // Ensure text layer is cached, then release `&mut self` borrow cleanly.
        let hit_data = {
            let Some(pt) = self.ensure_page_text(bid, page_idx) else {
                dismiss_dict_hover(self, effects);
                return;
            };
            let Some(hit_idx) = hit_test_char(pt, nx, ny) else {
                dismiss_dict_hover(self, effects);
                return;
            };
            let r = pt.chars[hit_idx].rect_norm;
            if nx < r[0] - 0.02 || nx > r[2] + 0.02 || ny < r[1] - 0.015 || ny > r[3] + 0.015 {
                dismiss_dict_hover(self, effects);
                return;
            }
            Self::build_scan_window_from_page(pt, hit_idx)
        };

        let Some((window, char_to_pt, pt_span)) = hit_data else {
            dismiss_dict_hover(self, effects);
            return;
        };

        let same_span = self.last_dict_scan.as_ref() == Some(&(bid, page_idx, pt_span.clone()))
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

        self.last_dict_scan = Some((bid, page_idx, pt_span));
        let max_words = self.config.raw.dict.max_phrase_words;
        let lookup = self
            .dict_reader
            .as_ref()
            .and_then(|r| r.lookup_scan(&window, max_words));

        let Some(result) = lookup else {
            dismiss_dict_hover(self, effects);
            return;
        };

        let underline_rects = if let Some(pt) = self.text_cache.get(&page_key) {
            let chars_iter = result
                .matched_char_ranges
                .iter()
                .flat_map(|r| r.clone())
                .filter_map(|ci| char_to_pt.get(ci).and_then(|o| *o))
                .filter_map(|pi| pt.chars.get(pi));
            merge_line_union_rects(chars_iter)
        } else {
            Vec::new()
        };

        let anchor_pane_rect = underline_rects
            .first()
            .and_then(|&r| self.page_norm_rect_to_pane(pane_id, page_idx, r))
            .unwrap_or([pane_pos.0, pane_pos.1, 48.0, 16.0]);
        let page_underline_rects = underline_rects.into_iter().map(|r| (page_idx, r)).collect();

        self.hover_grace_seq += 1;
        let seq = self.hover_grace_seq;
        self.float = Some(FloatSurfaceState {
            pane_id,
            tier: FloatTier::Tier1Hover,
            anchor_pane_rect,
            preferred_w: self.config.raw.dict.float_max_width,
            preferred_h: self.config.raw.dict.float_max_height,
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

    /// Wrap columns for dictionary float lines, replicating the
    /// renderer's geometry (card width clamped into the pane, minus
    /// hairlines/padding, over the monospace char advance). Scroll
    /// limits and entry starts must use the same wrap as rendering or
    /// the bottom of the card becomes unreachable at narrow widths.
    pub fn dict_wrap_cols_for_float(&self, f: &FloatSurfaceState) -> usize {
        let (vw, vh) = self
            .layout
            .pane_by_id(f.pane_id)
            .map(|p| p.last_viewport)
            .unwrap_or((800.0, 600.0));
        let card_w = f.compute_rect_in_pane(vw, vh)[2];
        let content_w = (card_w - 2.0 - 28.0).max(40.0);
        let advance = (self.config.raw.theme.font_sizes.which_key * 0.62).max(4.0);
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
            tier: FloatTier::Tier3Focused,
            anchor_pane_rect,
            preferred_w: self.config.raw.dict.float_max_width,
            preferred_h: self.config.raw.dict.float_max_height,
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

    pub(super) fn lookup_selection_dict(&mut self, effects: &mut Vec<EngineEffect>) {
        let Some(sel) = self.selection.clone() else {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "No selection",
                "Select text or use :dict <term>",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        };
        let pane_id = self.active_pane().id;
        let extracted = {
            let sel_text = self.selection_yank_text(&sel).unwrap_or_default();
            // Selection start is the lexicographically smaller
            // (page, idx) endpoint — anchor/head may be reversed,
            // and each page has its own char indices.
            let (start_page, start_idx) =
                if (sel.anchor_page, sel.anchor_idx) <= (sel.head_page, sel.head_idx) {
                    (sel.anchor_page, sel.anchor_idx)
                } else {
                    (sel.head_page, sel.head_idx)
                };
            let Some(pt) = self
                .ensure_page_text(sel.version.buffer_id, start_page)
                .cloned()
            else {
                return;
            };
            let mut page_underline_rects: Vec<(u32, [f32; 4])> = Vec::new();
            let ((lo_p, _), (hi_p, _)) = sel.ordered();
            for page in lo_p..=hi_p {
                let Some(ptext) = self.ensure_page_text(sel.version.buffer_id, page).cloned()
                else {
                    continue;
                };
                for r in sel.line_rects(page, &ptext) {
                    page_underline_rects.push((page, r));
                }
            }
            let scan_res = Self::build_scan_window_from_page(&pt, start_idx).map(|(w, _, _)| w);
            (sel_text, page_underline_rects, scan_res, start_page)
        };
        let (sel_text, page_underline_rects, scan_win, start_page) = extracted;
        let anchor_pane_rect = page_underline_rects
            .first()
            .and_then(|&(pg, r)| self.page_norm_rect_to_pane(pane_id, pg, r))
            .unwrap_or_else(|| {
                let (vw, vh) = self.active_pane().last_viewport;
                [vw * 0.5 - 120.0, vh * 0.35, 240.0, 20.0]
            });
        let _ = start_page;
        self.dict_lookup_and_install(
            sel_text,
            scan_win,
            page_underline_rects,
            anchor_pane_rect,
            pane_id,
            effects,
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
        effects: &mut Vec<EngineEffect>,
    ) {
        let max_words = self.config.raw.dict.max_phrase_words;
        let Some(reader) = &self.dict_reader else {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "No dictionaries installed",
                "Import a Yomitan v3 .zip with :dict.import <path>",
            );
            effects.push(EngineEffect::Toast(t));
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
            let t = self.push_toast(
                NotifySeverity::Info,
                "No definition found",
                text.trim().to_owned(),
            );
            effects.push(EngineEffect::Toast(t));
            return;
        };
        self.install_dict_float(pane_id, anchor_pane_rect, result, rects);
    }

    /// `K` in visual mode: dictionary lookup for the visual
    /// selection (or the word under the caret in Caret kind).
    pub(super) fn lookup_visual_dict(&mut self, effects: &mut Vec<EngineEffect>) {
        self.clear_visual_pendings();
        let Some(vis) = self.visual.clone() else {
            return;
        };
        let bid = vis.buffer_id;
        let pane_id = self.active_pane().id;
        let (first, last) = if vis.kind == crate::pane::visual::VisualKind::Caret {
            let Some(text) = self.ensure_page_text(bid, vis.cursor.page).cloned() else {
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
            let Some(text) = self.ensure_page_text(bid, page).cloned() else {
                continue;
            };
            if text.chars.is_empty() {
                continue;
            }
            let lo = if page == first.page { first.idx } else { 0 };
            let hi = if page == last.page {
                last.idx.min(text.chars.len() - 1)
            } else {
                text.chars.len() - 1
            };
            if lo <= hi {
                let seg = crate::text::normalize_selected_text(&text.chars[lo..=hi]);
                if !seg.is_empty() {
                    parts.push(seg);
                }
            }
            if page == first.page {
                scan_win = Self::build_scan_window_from_page(&text, lo).map(|(w, _, _)| w);
            }
            for r in self.visual_page_rects(bid, page).0 {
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
                let (vw, vh) = self.active_pane().last_viewport;
                [vw * 0.5 - 120.0, vh * 0.35, 240.0, 20.0]
            });
        self.dict_lookup_and_install(text, scan_win, rects, anchor_pane_rect, pane_id, effects);
    }

    /// Click/keyboard activation of a dictionary entry: set the
    /// active entry, scroll it into view, and promote to focused.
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
        f.tier = FloatTier::Tier3Focused;
        let (lines, starts) = crate::float::build_dict_render_lines(result, wrap_cols);
        let _ = lines;
        let max_scroll = lines
            .len()
            .saturating_sub(crate::float::FLOAT_VISIBLE_DICT_LINES);
        *scroll_line = starts.get(idx).copied().unwrap_or(0).min(max_scroll);
    }

    pub(super) fn lookup_manual_dict(&mut self, term: &str, effects: &mut Vec<EngineEffect>) {
        let trimmed = term.trim();
        if trimmed.is_empty() {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "Usage: :dict <term>",
                "Enter a word or phrase",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }
        let Some(reader) = &self.dict_reader else {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "No dictionaries installed",
                "Import a Yomitan v3 .zip with :dict.import <path>",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        };
        let Some(result) = reader.lookup_term(trimmed) else {
            let t = self.push_toast(
                NotifySeverity::Info,
                "No definition found",
                trimmed.to_owned(),
            );
            effects.push(EngineEffect::Toast(t));
            return;
        };
        let pane = self.active_pane();
        let pane_id = pane.id;
        let (vw, vh) = pane.last_viewport;
        let pw = self.config.raw.dict.float_max_width;
        let ph = self.config.raw.dict.float_max_height;
        // A manual lookup is not the hover-scanned span: clear the
        // scan marker or a later hover of the old word would wrongly
        // treat this float as that word's hover card.
        self.last_dict_scan = None;
        self.install_dict_float(
            pane_id,
            [
                (vw - pw).max(16.0) * 0.5,
                (vh - ph).max(16.0) * 0.35,
                pw,
                0.0,
            ],
            result,
            Vec::new(),
        );
    }

    pub(super) fn import_dict_async(&mut self, raw_path: &str, effects: &mut Vec<EngineEffect>) {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "Usage: :dict.import <path>",
                "Supply a Yomitan v3 .zip file or folder",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }
        let path = expand_tilde(Path::new(trimmed));
        let db_path = self.xdg.dicts_db();
        let tx = self.worker_events_tx.clone();
        let t = self.push_toast(
            NotifySeverity::Info,
            "Importing dictionary…",
            path.display().to_string(),
        );
        effects.push(EngineEffect::Toast(t));
        std::thread::spawn(move || {
            let results = import_yomitan_path(&db_path, &path);
            crate::render::pool::send_event(&tx, WorkerEvent::DictImportFinished { results });
        });
    }

    pub(super) fn open_dict_list_float(&mut self, effects: &mut Vec<EngineEffect>) {
        let dicts = match list_dictionaries(&self.xdg.dicts_db()) {
            Ok(d) => d,
            Err(err) => {
                let t = self.push_toast(NotifySeverity::Error, "Dict list failed", err);
                effects.push(EngineEffect::Toast(t));
                return;
            }
        };
        if dicts.is_empty() {
            let t = self.push_toast(
                NotifySeverity::Info,
                "No dictionaries installed",
                "Run :dict.import <path_to_yomitan_v3.zip>",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }
        let lines: Vec<String> = dicts
            .iter()
            .map(|d| {
                let state = if d.enabled { "ON " } else { "OFF" };
                format!(
                    "[{state}] prio {:<3} · {} ({}) · {} entries",
                    d.priority, d.title, d.revision, d.entry_count
                )
            })
            .collect();
        let full_text = lines.join("\n");
        let pane = self.active_pane();
        let (vw, vh) = pane.last_viewport;
        self.float = Some(FloatSurfaceState {
            pane_id: pane.id,
            tier: FloatTier::Tier3Focused,
            anchor_pane_rect: [vw * 0.5 - 260.0, vh * 0.25, 520.0, 20.0],
            preferred_w: 520.0,
            preferred_h: 340.0,
            hover_seq: self.hover_grace_seq,
            pointer_over_link: false,
            pointer_over_card: false,
            payload: FloatPayload::PipeOutput {
                title: "Installed Dictionaries".to_owned(),
                source_page: 0,
                lines,
                scroll_line: 0,
                full_text,
            },
        });
    }

    pub(super) fn cmd_toggle_dict(&mut self, title: &str, effects: &mut Vec<EngineEffect>) {
        let t = title.trim();
        if t.is_empty() {
            let toast = self.push_toast(NotifySeverity::Warn, "Usage: :dict.toggle <title>", "");
            effects.push(EngineEffect::Toast(toast));
            return;
        }
        let db = self.xdg.dicts_db();
        match toggle_dictionary(&db, t) {
            Ok(enabled) => {
                self.dict_reader = DictReader::open_readonly(&db);
                let toast = self.push_toast(
                    NotifySeverity::Ok,
                    "Dictionary updated",
                    format!("\"{t}\" {}", if enabled { "enabled" } else { "disabled" }),
                );
                effects.push(EngineEffect::Toast(toast));
            }
            Err(err) => {
                let toast = self.push_toast(NotifySeverity::Error, "Toggle failed", err);
                effects.push(EngineEffect::Toast(toast));
            }
        }
    }

    pub(super) fn cmd_remove_dict(&mut self, title: &str, effects: &mut Vec<EngineEffect>) {
        let t = title.trim();
        if t.is_empty() {
            let toast = self.push_toast(NotifySeverity::Warn, "Usage: :dict.remove <title>", "");
            effects.push(EngineEffect::Toast(toast));
            return;
        }
        let db = self.xdg.dicts_db();
        match remove_dictionary(&db, t) {
            Ok(()) => {
                self.dict_reader = DictReader::open_readonly(&db);
                let toast = self.push_toast(NotifySeverity::Ok, "Dictionary removed", t.to_owned());
                effects.push(EngineEffect::Toast(toast));
            }
            Err(err) => {
                let toast = self.push_toast(NotifySeverity::Error, "Remove failed", err);
                effects.push(EngineEffect::Toast(toast));
            }
        }
    }

    pub(super) fn cmd_priority_dict(&mut self, args: &[String], effects: &mut Vec<EngineEffect>) {
        if args.len() < 2 {
            let toast = self.push_toast(
                NotifySeverity::Warn,
                "Usage: :dict.priority <title> <num>",
                "",
            );
            effects.push(EngineEffect::Toast(toast));
            return;
        }
        let Some(prio) = args.last().and_then(|s| s.parse::<i64>().ok()) else {
            let toast = self.push_toast(
                NotifySeverity::Warn,
                "Invalid priority",
                "Expected integer priority after title",
            );
            effects.push(EngineEffect::Toast(toast));
            return;
        };
        let title = args[..args.len() - 1].join(" ");
        let db = self.xdg.dicts_db();
        match set_dictionary_priority(&db, &title, prio) {
            Ok(()) => {
                self.dict_reader = DictReader::open_readonly(&db);
                let toast = self.push_toast(
                    NotifySeverity::Ok,
                    "Priority updated",
                    format!("\"{title}\" priority set to {prio}"),
                );
                effects.push(EngineEffect::Toast(toast));
            }
            Err(err) => {
                let toast = self.push_toast(NotifySeverity::Error, "Priority update failed", err);
                effects.push(EngineEffect::Toast(toast));
            }
        }
    }
}
