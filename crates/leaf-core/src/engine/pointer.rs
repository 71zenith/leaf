use super::*;
use crate::pane::visual::{VisualKind, VisualPos};

impl AppState {
    pub fn ensure_page_text(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> Option<&PageTextData> {
        let (path, format, version, mu_idx) = {
            let buf = self.buffers.get(buffer_id)?;
            if page_idx as usize >= buf.page_count() {
                return None;
            }
            (
                buf.path.clone(),
                buf.format,
                buf.version(),
                buf.mupdf_page_index(page_idx as usize),
            )
        };
        let key = crate::buffer::PageKey::new(version, page_idx);
        if !self.text_cache.contains_key(&key) {
            let doc_key = version;
            // Only Ok results are cached: an extraction failure must
            // not poison the page until reload (empty-but-Ok pages
            // are cached as before).
            let extracted = if let Some(doc) = self.main_docs.get(&doc_key) {
                extract_page_text_from_doc(doc, mu_idx).ok()
            } else if let Ok(doc) =
                crate::buffer::open_doc_with_epub_cfg(&path, format, &self.config.raw.epub)
            {
                let res = extract_page_text_from_doc(&doc, mu_idx).ok();
                self.main_docs.insert(doc_key, doc);
                res
            } else {
                None
            };
            if let Some(data) = extracted {
                self.text_cache.insert(key, data);
            }
        }
        self.text_cache.get(&key)
    }

    pub fn ensure_page_links(&mut self, buffer_id: BufferId, page_idx: u32) -> &[PageLink] {
        let maybe_meta = self.buffers.get(buffer_id).and_then(|buf| {
            (page_idx as usize).lt(&buf.page_count()).then(|| {
                (
                    buf.path.clone(),
                    buf.format,
                    buf.version(),
                    buf.mupdf_page_index(page_idx as usize),
                )
            })
        });
        let Some((path, format, version, mu_idx)) = maybe_meta else {
            return &[];
        };
        let key = crate::buffer::PageKey::new(version, page_idx);
        if !self.link_cache.contains_key(&key) {
            let doc_key = version;
            let extracted = if let Some(doc) = self.main_docs.get(&doc_key) {
                extract_page_links_from_doc(doc, page_idx, mu_idx).ok()
            } else if let Ok(doc) =
                crate::buffer::open_doc_with_epub_cfg(&path, format, &self.config.raw.epub)
            {
                let res = extract_page_links_from_doc(&doc, page_idx, mu_idx).ok();
                self.main_docs.insert(doc_key, doc);
                res
            } else {
                None
            };
            if let Some(links) = extracted {
                self.link_cache.insert(key, links);
            }
        }
        self.link_cache
            .get(&key)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Images on a page (normalized rects), extracted on demand
    /// from the main-thread document handle and LRU-cached. Pages
    /// without a main doc (async-opened) yield no images.
    pub fn ensure_page_images(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> Option<std::sync::Arc<Vec<[f32; 4]>>> {
        let (version, mu_idx) = {
            let buf = self.buffers.get(buffer_id)?;
            if page_idx as usize >= buf.page_count() {
                return None;
            }
            (buf.version(), buf.mupdf_page_index(page_idx as usize))
        };
        let key = crate::buffer::PageKey::new(version, page_idx);
        if let Some(hit) = self.image_cache.get(&key) {
            return Some(std::sync::Arc::clone(hit));
        }
        let doc = match self.main_docs.get(&version) {
            Some(doc) => doc.clone(),
            None => {
                let buf = self.buffers.get(version.buffer_id)?;
                let doc = crate::buffer::open_doc_with_epub_cfg(
                    &buf.path.clone(),
                    buf.format,
                    &self.config.raw.epub,
                )
                .ok()?;
                self.main_docs.insert(version, doc.clone());
                doc
            }
        };
        let rects = crate::text::extract_page_images_from_doc(
            &doc,
            mu_idx,
            self.config.raw.general.min_hint_image_pt,
        )
        .ok()?;
        let arc = std::sync::Arc::new(rects);
        self.image_cache.insert(key, std::sync::Arc::clone(&arc));
        Some(arc)
    }

    pub(super) fn prune_inactive_main_docs(&mut self) {
        let mut active: SmallVec<[crate::buffer::BufferVersion; 2]> = SmallVec::new();
        for pane in self.layout.iter() {
            if let Some(bid) = pane.buffer_id
                && let Some(buf) = self.buffers.get(bid)
            {
                let key = buf.version();
                if !active.contains(&key) {
                    active.push(key);
                }
            }
        }
        self.main_docs.retain(|k, _| active.contains(k));
    }

    pub fn page_point_at_pane_pos(
        &self,
        slot: SplitSlot,
        pane_pos: (f32, f32),
    ) -> Option<(crate::buffer::PageKey, f32, f32)> {
        let pane = self.layout.active_pane(slot);
        let bid = pane.buffer_id?;
        let buf = self.buffers.get(bid)?;
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let layout = compute_layout_with_metrics(
            buf,
            &view,
            pane.anchor,
            pane.just_jumped,
            vw,
            vh,
            self.layout_metrics(),
        );
        let (px, py) = pane_pos;
        // Hit-test against the DISPLAY scroll (smooth offset included),
        // matching what is drawn this frame.
        let (disp_sx, disp_sy) = crate::pane::effective_display_scroll(pane, &layout, vw, vh);
        for row in &layout.rows {
            for p in &row.pages {
                let left = p.doc_x - disp_sx;
                let top = p.doc_y - disp_sy;
                if px >= left && px <= left + p.width_px && py >= top && py <= top + p.height_px {
                    let nx = ((px - left) / p.width_px.max(1.0)).clamp(0.0, 1.0);
                    let ny = ((py - top) / p.height_px.max(1.0)).clamp(0.0, 1.0);
                    return Some((buf.page_key(p.page_idx), nx, ny));
                }
            }
        }
        None
    }

    pub fn link_at_pane_pos(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) -> Option<PageLink> {
        let slot = self.slot_for_pane_id(pane_id)?;
        let (page_key, nx, ny) = self.page_point_at_pane_pos(slot, pane_pos)?;
        let links = self.ensure_page_links(page_key.version.buffer_id, page_key.page);
        links
            .iter()
            .find(|l| {
                nx >= l.rect_norm[0]
                    && nx <= l.rect_norm[2]
                    && ny >= l.rect_norm[1]
                    && ny <= l.rect_norm[3]
            })
            .cloned()
    }

    pub fn on_pane_pointer_moved(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
    ) -> Vec<EngineEffect> {
        self.on_pane_pointer_moved_with_mods(pane_id, pane_pos, (false, false, false))
    }

    pub fn on_pane_pointer_moved_with_mods(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
        mods: (bool, bool, bool),
    ) -> Vec<EngineEffect> {
        let mut effects = Vec::new();
        self.last_pane_cursor_pos = Some(pane_pos);

        if self.mode == InputMode::Magnify
            && let Some(slot) = self.slot_for_pane_id(pane_id)
            && slot == self.active_slot
        {
            if let Some((ox, oy)) = self.pointer_drag_origin
                && (pane_pos.0 - ox).powi(2) + (pane_pos.1 - oy).powi(2)
                    > self.config.raw.mouse.click_drag_px.powi(2)
            {
                self.pointer_drag_moved = true;
            }
            let (vw, vh) = self.active_pane().last_viewport;
            if let Some(mag) = &mut self.magnify {
                mag.on_mouse_move(pane_pos, vw, vh);
            }
            self.schedule_renders_for_slot(slot);
            return effects;
        }

        if self.mode == InputMode::RegionSelect {
            if let Some(reg) = &mut self.region_select
                && reg.pane_id == pane_id
                && reg.start_pos.is_some()
            {
                reg.cur_pos = Some(pane_pos);
            }
            return effects;
        }

        // Visual mode: dragging from a mouse press extends the head
        // (4px threshold for Char/Line so pointer tremor doesn't
        // extend; Caret follows freely). Edge auto-scroll applies.
        if self.mode == InputMode::Visual {
            if let Some((ox, oy)) = self.pointer_drag_origin {
                let beyond = (pane_pos.0 - ox).powi(2) + (pane_pos.1 - oy).powi(2)
                    > self.config.raw.mouse.click_drag_px.powi(2);
                if beyond {
                    self.pointer_drag_moved = true;
                }
                let is_caret = self
                    .visual
                    .as_ref()
                    .is_some_and(|v| v.kind == VisualKind::Caret);
                if (beyond || is_caret)
                    && let Some(slot) = self.slot_for_pane_id(pane_id)
                    && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos)
                    && self
                        .visual
                        .as_ref()
                        .is_some_and(|v| v.buffer_id == page_key.version.buffer_id)
                    && let Some(text) =
                        self.ensure_page_text(page_key.version.buffer_id, page_key.page)
                    && let Some(idx) = hit_test_char(text, nx, ny)
                {
                    if let Some(v) = &mut self.visual {
                        v.cursor = VisualPos {
                            page: page_key.page,
                            idx,
                        };
                        if v.kind == VisualKind::Caret {
                            v.anchor = v.cursor;
                        }
                        v.curswant = -1.0;
                    }
                    self.visual_ensure_visible();
                    self.schedule_renders_for_slot(slot);
                }
            }
            return effects;
        }
        // Other keyboard submodes own the pointer too: no hover
        // peeks/dict scans/drag extensions underneath hint labels. A
        // leftover dragging selection from a pre-submode press also
        // stops extending here.
        if matches!(
            self.mode,
            InputMode::LinkHints | InputMode::MarkSet | InputMode::MarkJump
        ) {
            if let Some(sel) = &mut self.selection {
                sel.is_dragging = false;
            }
            return effects;
        }

        let prev_link = self.hovered_link.as_ref().map(|(_, l)| l.clone());
        let link = self.link_at_pane_pos(pane_id, pane_pos);
        self.hovered_link = link.clone().map(|l| (pane_id, l));

        // 250ms hover grace bridge over link OR Tier 1 card.
        if let Some(l) = &link {
            let is_peekable =
                matches!(l.target, LinkTarget::Internal { .. }) || l.uri.contains('#');
            if is_peekable {
                // Q14: identity is uri + source page + target + rect, not
                // uri alone (internal links commonly share `uri == ""`).
                let same_link = prev_link.as_ref().is_some_and(|p| {
                    p.uri == l.uri
                        && p.source_page == l.source_page
                        && p.target == l.target
                        && p.rect_norm == l.rect_norm
                }) && self
                    .float
                    .as_ref()
                    .is_some_and(|f| f.tier == FloatTier::Tier1Hover);
                if same_link {
                    if let Some(f) = &mut self.float {
                        f.pointer_over_link = true;
                        self.hover_grace_seq += 1;
                        f.hover_seq = self.hover_grace_seq;
                    }
                } else if self
                    .float
                    .as_ref()
                    .is_none_or(|f| f.tier == FloatTier::Tier1Hover)
                {
                    let anchor = self
                        .link_rect_in_pane(pane_id, l)
                        .unwrap_or([pane_pos.0, pane_pos.1, 20.0, 16.0]);
                    self.open_link_peek_float(pane_id, l, anchor, FloatTier::Tier1Hover);
                }
            }
        } else if let Some(f) = &mut self.float
            && f.tier == FloatTier::Tier1Hover
            && f.pointer_over_link
        {
            f.pointer_over_link = false;
            if !f.pointer_over_card {
                self.hover_grace_seq += 1;
                f.hover_seq = self.hover_grace_seq;
                effects.push(EngineEffect::StartHoverGraceTimer(f.hover_seq));
            }
        }

        if link.is_none() && self.selection.as_ref().is_none_or(|s| !s.is_dragging) {
            self.try_dict_hover_scan(pane_id, pane_pos, mods, &mut effects);
        }

        if let Some((ox, oy)) = self.pointer_drag_origin
            && !self.pointer_drag_moved
        {
            let dx = pane_pos.0 - ox;
            let dy = pane_pos.1 - oy;
            if dx * dx + dy * dy >= self.config.raw.mouse.click_drag_px.powi(2) {
                self.pointer_drag_moved = true;
                // Trigger selection guard if user starts dragging on an image/scanned page!
                if self.selection.as_ref().is_none_or(|s| !s.is_dragging)
                    && let Some(slot) = self.slot_for_pane_id(pane_id)
                    && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos)
                {
                    if let Some(text) =
                        self.ensure_page_text(page_key.version.buffer_id, page_key.page)
                        && let Some(idx) = hit_test_char(text, nx, ny)
                    {
                        // Anchor at the press char when the drag
                        // started on a link (recorded at pointer-down).
                        let (anchor_page, anchor_idx) = match self.selection_press_anchor {
                            Some((press_key, pidx)) if press_key.version == page_key.version => {
                                (press_key.page, pidx)
                            }
                            _ => (page_key.page, idx),
                        };
                        self.selection = Some(SelectionState {
                            version: page_key.version,
                            anchor_page,
                            anchor_idx,
                            head_page: page_key.page,
                            head_idx: idx,
                            is_dragging: true,
                        });
                        self.refresh_selection_or_search_flag();
                    } else {
                        self.pointer_drag_origin = None;
                        self.push_toast(
                            NotifySeverity::Warn,
                            "No text layer",
                            "No text layer — use OCR pipe",
                        );
                    }
                }
            }
        }

        if let Some((sel_bid, sel_epoch)) = self
            .selection
            .as_ref()
            .filter(|s| s.is_dragging)
            .map(|s| (s.version.buffer_id, s.version.epoch))
            && let Some(slot) = self.slot_for_pane_id(pane_id)
            && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos)
            && page_key.version.buffer_id == sel_bid
            && page_key.version.epoch == sel_epoch
            && let Some(text) = self.ensure_page_text(sel_bid, page_key.page)
            && let Some(idx) = hit_test_char(text, nx, ny)
            && let Some(s) = &mut self.selection
        {
            s.head_page = page_key.page;
            s.head_idx = idx;
        }
        effects
    }

    pub fn on_pane_pointer_down(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
    ) -> Vec<EngineEffect> {
        let effects = Vec::new();
        self.last_pane_cursor_pos = Some(pane_pos);

        if self.mode == InputMode::RegionSelect {
            self.region_select = Some(RegionSelectState {
                pipe_name: self
                    .region_select
                    .as_ref()
                    .and_then(|r| r.pipe_name.clone()),
                pane_id,
                start_pos: Some(pane_pos),
                cur_pos: Some(pane_pos),
            });
            return effects;
        }

        if self.mode == InputMode::Magnify {
            // Plain click (no drag) exits magnify on release.
            self.pointer_drag_origin = Some(pane_pos);
            self.pointer_drag_moved = false;
            return effects;
        }
        if self.mode == InputMode::Visual {
            // Mouse is first-class in Visual too: click places the
            // caret (restarting the anchor there), double-click
            // selects the word, dragging extends the selection head.
            // A mouse reposition cancels keyboard pendings (yank
            // operator, find, count) so they cannot fire from the
            // clicked origin, and drops any stale mouse selection.
            self.clear_visual_pendings();
            self.selection = None;
            self.refresh_selection_or_search_flag();
            self.pointer_drag_origin = Some(pane_pos);
            self.pointer_drag_moved = false;
            let now = Instant::now();
            let click_count = match self.click_state {
                Some((prev_t, prev_pane, prev_pos, prev_cnt))
                    if prev_pane == pane_id
                        && now.duration_since(prev_t)
                            <= Duration::from_millis(self.config.raw.mouse.double_click_ms)
                        && (pane_pos.0 - prev_pos.0).hypot(pane_pos.1 - prev_pos.1)
                            <= self.config.raw.mouse.double_click_px =>
                {
                    (prev_cnt % 3) + 1
                }
                _ => 1,
            };
            if let Some(slot) = self.slot_for_pane_id(pane_id)
                && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos)
                && self
                    .visual
                    .as_ref()
                    .is_some_and(|v| v.buffer_id == page_key.version.buffer_id)
                && let Some(text) = self.ensure_page_text(page_key.version.buffer_id, page_key.page)
                && let Some(idx) = hit_test_char(text, nx, ny)
            {
                if click_count >= 2 {
                    let (wa, wb) = word_bounds_around(text, idx);
                    if let Some(v) = &mut self.visual {
                        v.kind = VisualKind::Char;
                        v.anchor = VisualPos {
                            page: page_key.page,
                            idx: wa,
                        };
                        v.cursor = VisualPos {
                            page: page_key.page,
                            idx: wb,
                        };
                        v.curswant = -1.0;
                    }
                } else if let Some(v) = &mut self.visual {
                    v.cursor = VisualPos {
                        page: page_key.page,
                        idx,
                    };
                    // Single click restarts the selection anchor at
                    // the click point (kind preserved).
                    v.anchor = v.cursor;
                    v.curswant = -1.0;
                }
                self.click_state = Some((now, pane_id, pane_pos, click_count));
                self.visual_ensure_visible();
                self.schedule_renders_for_slot(slot);
            }
            return effects;
        }
        if matches!(self.mode, InputMode::MarkSet | InputMode::MarkJump) {
            // Clicking cancels the mark prompt (like Esc); swallow
            // the matching release so it can't clear a selection.
            self.exit_submode_to_base();
            self.swallow_next_pointer_up = true;
            return effects;
        }
        if self.mode == InputMode::LinkHints {
            // Record the press so the release can act as a click
            // (follow, or peek when hinting with `F`).
            self.pointer_drag_origin = Some(pane_pos);
            self.pointer_drag_moved = false;
            self.click_state = Some((Instant::now(), pane_id, pane_pos, 1));
            return effects;
        }
        // Pointer input must not spawn a mouse selection (or follow
        // links) underneath keyboard submodes: stale hint rects and a
        // parallel selection would corrupt both interactions.
        if matches!(
            self.mode,
            InputMode::Visual | InputMode::LinkHints | InputMode::MarkSet | InputMode::MarkJump
        ) {
            return effects;
        }

        // Dismiss `dismiss_on_unhandled` Tier 3 float when clicking document outside it.
        if self
            .float
            .as_ref()
            .is_some_and(|f| f.tier == FloatTier::Tier3Focused && f.dismiss_on_unhandled())
        {
            self.float = None;
        }

        let now = Instant::now();
        let click_count = match self.click_state {
            Some((prev_t, prev_pane, prev_pos, prev_cnt))
                if prev_pane == pane_id
                    && now.duration_since(prev_t)
                        <= Duration::from_millis(self.config.raw.mouse.double_click_ms)
                    && (pane_pos.0 - prev_pos.0).hypot(pane_pos.1 - prev_pos.1)
                        <= self.config.raw.mouse.double_click_px =>
            {
                (prev_cnt % 3) + 1
            }
            _ => 1,
        };
        self.click_state = Some((now, pane_id, pane_pos, click_count));
        self.pointer_drag_moved = false;
        self.pointer_drag_origin = None;

        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return effects;
        };
        let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos) else {
            self.selection = None;
            self.refresh_selection_or_search_flag();
            return effects;
        };
        let bid = page_key.version.buffer_id;
        let page_idx = page_key.page;

        if click_count == 2
            && let Some(link) = self.link_at_pane_pos(pane_id, pane_pos)
            && let LinkTarget::Internal {
                page_idx: tp,
                norm_x,
                norm_y,
            } = link.target
        {
            // Double-clicking an internal link jumps immediately and closes peek float.
            self.float = None;
            self.jump_to_page_xy(slot, tp, norm_x.unwrap_or(0.0), norm_y.unwrap_or(0.0), true);
            return effects;
        }

        self.pointer_drag_origin = Some(pane_pos);

        if click_count >= 2 {
            if let Some(text) = self.ensure_page_text(bid, page_idx)
                && let Some(idx) = hit_test_char(text, nx, ny)
            {
                let (anchor_idx, head_idx) = if click_count == 2 {
                    word_bounds_around(text, idx)
                } else {
                    line_bounds_around(text, idx)
                };
                self.selection = Some(SelectionState {
                    version: page_key.version,
                    anchor_page: page_idx,
                    anchor_idx,
                    head_page: page_idx,
                    head_idx,
                    is_dragging: false,
                });
                self.refresh_selection_or_search_flag();
            } else {
                self.push_toast(
                    NotifySeverity::Warn,
                    "No text layer",
                    "No text layer — use OCR pipe",
                );
            }
        } else {
            let over_link = self.link_at_pane_pos(pane_id, pane_pos).is_some();
            if over_link {
                // Record the press char so a drag starting on the
                // link anchors at the press, not the threshold point.
                self.selection_press_anchor = self
                    .ensure_page_text(bid, page_idx)
                    .and_then(|text| hit_test_char(text, nx, ny))
                    .map(|idx| (page_key, idx));
            } else if let Some(text) = self.ensure_page_text(bid, page_idx)
                && !text.chars.is_empty()
                && let Some(idx) = hit_test_char(text, nx, ny)
            {
                self.selection = Some(SelectionState {
                    version: page_key.version,
                    anchor_page: page_idx,
                    anchor_idx: idx,
                    head_page: page_idx,
                    head_idx: idx,
                    is_dragging: true,
                });
                self.refresh_selection_or_search_flag();
            }
        }
        effects
    }

    /// Yank the active selection iff the click lands inside it
    /// (char-level check). Returns true when yanked.
    fn yank_selection_if_clicked_inside(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
        effects: &mut Vec<EngineEffect>,
    ) -> bool {
        let Some(sel) = self.selection.clone() else {
            return false;
        };
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return false;
        };
        let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos) else {
            return false;
        };
        if page_key.version != sel.version {
            return false;
        }
        let Some((lo, hi)) = sel.segment_range(page_key.page) else {
            return false;
        };
        let Some(text) = self.text_cache.peek(&page_key) else {
            return false;
        };
        let Some(idx) = hit_test_char(text, nx, ny) else {
            return false;
        };
        if !(lo..=hi.min(text.chars.len().saturating_sub(1))).contains(&idx) {
            return false;
        }
        self.yank_selection(effects);
        true
    }

    /// Peek the link/image under the cursor (Tier-1 hover float;
    /// external links toast their URL). Returns true when handled.
    fn peek_link_or_image_at(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) -> bool {
        if let Some(link) = self.link_at_pane_pos(pane_id, pane_pos) {
            match &link.target {
                LinkTarget::Internal { .. } => {
                    let anchor = self
                        .link_rect_in_pane(pane_id, &link)
                        .unwrap_or([pane_pos.0, pane_pos.1, 140.0, 18.0]);
                    self.open_link_peek_float(pane_id, &link, anchor, FloatTier::Tier1Hover);
                }
                LinkTarget::External(url) => {
                    self.push_toast(NotifySeverity::Info, "External link URL", url.clone());
                }
            }
            return true;
        }
        // Image under the cursor: peek it like a link target.
        if let Some(slot) = self.slot_for_pane_id(pane_id)
            && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos)
            && let Some(images) = self.ensure_page_images(page_key.version.buffer_id, page_key.page)
            && let Some(rect) = images
                .iter()
                .find(|r| nx >= r[0] && nx <= r[2] && ny >= r[1] && ny <= r[3])
                .copied()
        {
            let synthetic = PageLink {
                rect_norm: rect,
                source_page: page_key.page,
                target: LinkTarget::Internal {
                    page_idx: page_key.page,
                    norm_x: Some((rect[0] + rect[2]) * 0.5),
                    norm_y: Some((rect[1] + rect[3]) * 0.5),
                },
                uri: String::new(),
            };
            let anchor = self
                .link_rect_in_pane(pane_id, &synthetic)
                .unwrap_or([pane_pos.0, pane_pos.1, 140.0, 18.0]);
            self.open_link_peek_float(pane_id, &synthetic, anchor, FloatTier::Tier1Hover);
            return true;
        }
        false
    }

    /// Follow the link under the cursor (external launch / internal
    /// jump). No-op when there is no link.
    fn follow_link_at(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) {
        if let Some(link) = self.link_at_pane_pos(pane_id, pane_pos)
            && let Some(slot) = self.slot_for_pane_id(pane_id)
        {
            match link.target {
                LinkTarget::External(url) => {
                    self.launch_external_url(&url);
                }
                LinkTarget::Internal {
                    page_idx,
                    norm_x,
                    norm_y,
                } => {
                    self.float = None;
                    self.jump_to_page_xy(
                        slot,
                        page_idx,
                        norm_x.unwrap_or(0.0),
                        norm_y.unwrap_or(0.0),
                        true,
                    );
                }
            }
        }
    }

    /// Right-click: dismiss this pane's float, then the configured
    /// `[mouse] right_click` action (`follow` default: yank inside
    /// selection, else follow link; Visual allows only the yank).
    pub fn on_pane_right_click(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
    ) -> Vec<EngineEffect> {
        let mut effects = Vec::new();
        if self.float.as_ref().is_some_and(|f| f.pane_id == pane_id) {
            self.float = None;
            return effects;
        }
        if matches!(
            self.mode,
            InputMode::Magnify
                | InputMode::RegionSelect
                | InputMode::LinkHints
                | InputMode::MarkSet
                | InputMode::MarkJump
        ) {
            return effects;
        }
        match self.config.raw.mouse.right_click {
            crate::config::MouseClickAction::Follow => {
                if self.yank_selection_if_clicked_inside(pane_id, pane_pos, &mut effects) {
                    return effects;
                }
                if self.mode == InputMode::Visual {
                    return effects;
                }
                self.follow_link_at(pane_id, pane_pos);
            }
            crate::config::MouseClickAction::Peek => {
                if !self.peek_link_or_image_at(pane_id, pane_pos) {
                    self.yank_selection_if_clicked_inside(pane_id, pane_pos, &mut effects);
                }
            }
            crate::config::MouseClickAction::Yank => {
                if self.selection.is_some() {
                    self.yank_selection(&mut effects);
                } else {
                    self.peek_link_or_image_at(pane_id, pane_pos);
                }
            }
        }
        effects
    }

    /// Middle-click: the configured `[mouse] middle_click` action
    /// (`peek` default). No-op in submodes and over sticky Tier3 floats.
    pub fn on_pane_middle_click(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
    ) -> Vec<EngineEffect> {
        let mut effects = Vec::new();
        if self.mode != InputMode::Normal && self.mode != InputMode::Library {
            return effects;
        }
        if self
            .float
            .as_ref()
            .is_some_and(|f| f.tier == FloatTier::Tier3Focused && !f.dismiss_on_unhandled())
        {
            return effects;
        }
        match self.config.raw.mouse.middle_click {
            crate::config::MouseClickAction::Peek => {
                if !self.peek_link_or_image_at(pane_id, pane_pos) {
                    self.yank_selection_if_clicked_inside(pane_id, pane_pos, &mut effects);
                }
            }
            crate::config::MouseClickAction::Follow => {
                if !self.yank_selection_if_clicked_inside(pane_id, pane_pos, &mut effects) {
                    self.follow_link_at(pane_id, pane_pos);
                }
            }
            crate::config::MouseClickAction::Yank => {
                if self.selection.is_some() {
                    self.yank_selection(&mut effects);
                } else {
                    self.peek_link_or_image_at(pane_id, pane_pos);
                }
            }
        }
        effects
    }

    /// Clear transient pointer-drag state (used on mode exits and
    /// welcome switches so a stale origin can't ghost-start a drag).
    pub fn clear_pointer_drag_state(&mut self) {
        self.pointer_drag_origin = None;
        self.pointer_drag_moved = false;
        self.click_state = None;
        self.swallow_next_pointer_up = false;
        self.selection_press_anchor = None;
    }

    pub fn has_pointer_drag_origin(&self) -> bool {
        self.pointer_drag_origin.is_some()
    }

    /// Visual-drag edge state: Some(dir) while a mouse press started
    /// in Visual mode is held near the pane's top/bottom edge.
    pub fn visual_edge_dir(&self, pane_id: PaneId) -> Option<i32> {
        if self.mode != InputMode::Visual || self.pointer_drag_origin.is_none() {
            return None;
        }
        let pos = self.last_pane_cursor_pos?;
        let slot = self.slot_for_pane_id(pane_id)?;
        let pane = self.layout.active_pane(slot);
        if pane.id != pane_id {
            return None;
        }
        let vh = pane.last_viewport.1;
        let edge_px = self.config.raw.view.edge_scroll_px;
        if pos.1 < edge_px {
            Some(-1)
        } else if pos.1 > vh - edge_px {
            Some(1)
        } else {
            None
        }
    }

    /// One visual-drag edge step: scroll toward the held edge and
    /// extend the caret head to the text now under the pointer.
    pub fn visual_edge_step(&mut self, pane_id: PaneId) -> bool {
        let Some(dir) = self.visual_edge_dir(pane_id) else {
            return false;
        };
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return false;
        };
        let (vh, view) = {
            let pane = self.layout.active_pane(slot);
            (pane.last_viewport.1, pane.effective_view())
        };
        match view.scroll_mode {
            ScrollMode::Paged => self.turn_row(slot, dir as isize),
            ScrollMode::Continuous => {
                let step = (vh * 0.12).max(view.scroll_step_px);
                self.scroll_pane_by(slot, 0.0, dir as f32 * step);
            }
        }
        self.schedule_renders_for_slot(slot);
        if let Some(pos) = self.last_pane_cursor_pos
            && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pos)
            && self
                .visual
                .as_ref()
                .is_some_and(|v| v.buffer_id == page_key.version.buffer_id)
            && let Some(text) = self.ensure_page_text(page_key.version.buffer_id, page_key.page)
            && let Some(idx) = hit_test_char(text, nx, ny)
            && let Some(v) = &mut self.visual
        {
            v.cursor = VisualPos {
                page: page_key.page,
                idx,
            };
            if v.kind == VisualKind::Caret {
                v.anchor = v.cursor;
            }
            v.curswant = -1.0;
            self.visual_ensure_visible();
        }
        self.visual_edge_dir(pane_id).is_some()
    }

    pub fn on_pane_pointer_up(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
    ) -> Vec<EngineEffect> {
        let effects = Vec::new();
        self.selection_press_anchor = None;
        if self.mode == InputMode::RegionSelect {
            return self.finish_region_select(pane_id, pane_pos);
        }
        if self.mode == InputMode::Magnify {
            let plain_click = self.pointer_drag_origin.take().is_some() && !self.pointer_drag_moved;
            if plain_click && self.config.raw.mouse.magnify_click_exit {
                self.exit_submode_to_base();
            }
            self.pointer_drag_moved = false;
            return effects;
        }
        if std::mem::take(&mut self.swallow_next_pointer_up) {
            self.pointer_drag_origin.take();
            self.pointer_drag_moved = false;
            return effects;
        }
        if self.mode == InputMode::LinkHints {
            // Clicking a link while hinting follows it directly
            // (exits the submode, then falls through to the normal
            // release/follow path below); with `F` (peek_only) it
            // peeks instead, like the keyboard path.
            if self.link_at_pane_pos(pane_id, pane_pos).is_some() {
                let peek_only = self.link_hints.as_ref().is_some_and(|h| h.peek_only);
                let clicked = self.link_at_pane_pos(pane_id, pane_pos);
                self.exit_submode_to_base();
                if peek_only {
                    self.pointer_drag_origin.take();
                    self.pointer_drag_moved = false;
                    if let Some(link) = clicked {
                        match &link.target {
                            LinkTarget::Internal { .. } => {
                                let anchor = self
                                    .link_rect_in_pane(pane_id, &link)
                                    .unwrap_or([pane_pos.0, pane_pos.1, 140.0, 18.0]);
                                self.open_link_peek_float(
                                    pane_id,
                                    &link,
                                    anchor,
                                    FloatTier::Tier3Focused,
                                );
                                if let Some(slot) = self.slot_for_pane_id(pane_id) {
                                    self.schedule_renders_for_slot(slot);
                                }
                            }
                            LinkTarget::External(url) => {
                                self.push_toast(
                                    NotifySeverity::Info,
                                    "External link URL",
                                    url.clone(),
                                );
                            }
                        }
                    }
                    return effects;
                }
            } else {
                self.pointer_drag_origin.take();
                self.pointer_drag_moved = false;
                return effects;
            }
        } else if matches!(
            self.mode,
            InputMode::Visual | InputMode::MarkSet | InputMode::MarkJump
        ) {
            self.pointer_drag_origin.take();
            self.pointer_drag_moved = false;
            if let Some(sel) = &mut self.selection {
                sel.is_dragging = false;
            }
            return effects;
        }

        let was_drag = self.pointer_drag_moved;
        let had_press = self.pointer_drag_origin.take().is_some();
        self.pointer_drag_moved = false;

        let valid_single_click = self.click_state.is_some_and(|(t, press_pane, _, c)| {
            press_pane == pane_id && c == 1 && t.elapsed() <= Duration::from_millis(800)
        });
        let click_count = self.click_state.map(|(_, _, _, c)| c).unwrap_or(1);

        if let Some(sel) = &mut self.selection
            && sel.is_dragging
        {
            sel.is_dragging = false;
            if !was_drag && click_count == 1 && sel.anchor_idx == sel.head_idx {
                self.selection = None;
            }
        } else if !was_drag && click_count == 1 {
            self.selection = None;
        }
        self.refresh_selection_or_search_flag();

        if had_press
            && !was_drag
            && valid_single_click
            && let Some(link) = self.link_at_pane_pos(pane_id, pane_pos)
            && let Some(slot) = self.slot_for_pane_id(pane_id)
        {
            match link.target {
                LinkTarget::External(url) => {
                    self.launch_external_url(&url);
                }
                LinkTarget::Internal {
                    page_idx,
                    norm_x,
                    norm_y,
                } => {
                    self.float = None;
                    self.jump_to_page_xy(
                        slot,
                        page_idx,
                        norm_x.unwrap_or(0.0),
                        norm_y.unwrap_or(0.0),
                        true,
                    );
                }
            }
        }
        effects
    }

    pub fn launch_external_url(&mut self, url: &str) {
        let trimmed = url.trim();
        let lower = trimmed.to_ascii_lowercase();
        let allowed = lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:");
        if !allowed {
            self.push_toast(NotifySeverity::Warn, "Blocked external URL scheme", trimmed);
            return;
        }
        match open::that_detached(trimmed) {
            Ok(()) => {
                self.push_toast(NotifySeverity::Info, "Opened external link", trimmed);
            }
            Err(err) => {
                self.push_toast(
                    NotifySeverity::Error,
                    "Failed to open link",
                    format!("{url}: {err}"),
                );
            }
        }
    }

    /// Gather yank text across every page the selection spans
    /// (segments joined with newlines).
    pub fn selection_yank_text(&mut self, sel: &SelectionState) -> Option<String> {
        let ((p0, _), (p1, _)) = sel.ordered();
        let mut parts: Vec<String> = Vec::new();
        for page in p0..=p1 {
            // A page whose text lookup fails (e.g. selection outlived
            // a page-count shrink) is skipped, not fatal to the yank.
            let Some(text) = self.ensure_page_text(sel.version.buffer_id, page) else {
                continue;
            };
            if text.chars.is_empty() {
                continue;
            }
            let Some((start, end)) = sel.segment_range(page) else {
                continue;
            };
            let hi = end.min(text.chars.len().saturating_sub(1));
            if start > hi {
                continue;
            }
            let seg = crate::text::normalize_selected_text(&text.chars[start..=hi]);
            if !seg.is_empty() {
                parts.push(seg);
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n"))
        }
    }

    /// Selection edge auto-scroll state: Some(dir) while a drag
    /// selection's pointer is within 28px of the pane's top/bottom.
    pub fn selection_edge_dir(&self, pane_id: PaneId) -> Option<i32> {
        let sel = self.selection.as_ref()?;
        if !sel.is_dragging {
            return None;
        }
        let pos = self.last_pane_cursor_pos?;
        let slot = self.slot_for_pane_id(pane_id)?;
        let pane = self.layout.active_pane(slot);
        if pane.id != pane_id {
            return None;
        }
        let vh = pane.last_viewport.1;
        let edge_px = self.config.raw.view.edge_scroll_px;
        if pos.1 < edge_px {
            Some(-1)
        } else if pos.1 > vh - edge_px {
            Some(1)
        } else {
            None
        }
    }

    /// One edge auto-scroll step: scroll the pane toward the edge the
    /// pointer is held at and extend the selection head to the text
    /// now under the (stationary) pointer. Returns true while the
    /// pointer remains in the edge zone (caller re-arms a timer).
    pub fn selection_edge_step(&mut self, pane_id: PaneId) -> bool {
        let Some(dir) = self.selection_edge_dir(pane_id) else {
            return false;
        };
        let Some(sel) = self.selection.clone() else {
            return false;
        };
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return false;
        };
        let (vh, view) = {
            let pane = self.layout.active_pane(slot);
            (pane.last_viewport.1, pane.effective_view())
        };
        match view.scroll_mode {
            ScrollMode::Paged => self.turn_row(slot, dir as isize),
            ScrollMode::Continuous => {
                let step = (vh * 0.12).max(view.scroll_step_px);
                self.scroll_pane_by(slot, 0.0, dir as f32 * step);
            }
        }
        self.schedule_renders_for_slot(slot);
        // Extend/retract the head to whatever text is now under the
        // stationary pointer after the scroll.
        if let Some(pos) = self.last_pane_cursor_pos
            && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pos)
            && page_key.version == sel.version
            && let Some(text) = self.ensure_page_text(sel.version.buffer_id, page_key.page)
            && let Some(idx) = hit_test_char(text, nx, ny)
            && let Some(s) = &mut self.selection
        {
            s.head_page = page_key.page;
            s.head_idx = idx;
        }
        self.refresh_selection_or_search_flag();
        self.selection_edge_dir(pane_id).is_some()
    }

    pub fn yank_selection(&mut self, effects: &mut Vec<EngineEffect>) {
        let Some(sel) = self.selection.clone() else {
            return;
        };
        if self.active_pane().buffer_id != Some(sel.version.buffer_id) {
            self.selection = None;
            self.refresh_selection_or_search_flag();
            self.push_toast(
                NotifySeverity::Warn,
                "Selection cleared",
                "Selection belonged to another document",
            );
            return;
        }
        let Some(yanked) = self.selection_yank_text(&sel) else {
            return;
        };
        if yanked.is_empty() {
            return;
        }
        self.record_yank(yanked.clone());
        let yank_chars = yanked.chars().count();
        effects.push(EngineEffect::CopyToClipboard(yanked));
        self.selection = None;
        self.refresh_selection_or_search_flag();
        self.push_toast(
            NotifySeverity::Ok,
            "Yanked selection",
            format!("{yank_chars} chars"),
        );
    }

    pub fn record_yank(&mut self, text: String) {
        let (src_path, src_page) = {
            let pane = self.active_pane();
            (
                pane.buffer_id
                    .and_then(|id| self.buffers.get(id))
                    .map(|b| b.path.clone()),
                pane.active_page,
            )
        };
        if let Some(store) = &self.store {
            store.push_yank(text.clone(), src_path, src_page);
        }
        self.yank_ring.retain(|s| s != &text);
        self.yank_ring.insert(0, text);
        if self.yank_ring.len() > 200 {
            self.yank_ring.truncate(200);
        }
    }

    pub(super) fn toggle_magnify(&mut self, cursor_pos: Option<(f32, f32)>) {
        if self.mode == InputMode::Magnify {
            self.exit_submode_to_base();
        } else {
            let (vw, vh) = self.active_pane().last_viewport;
            self.mode = InputMode::Magnify;
            self.magnify = Some(MagnifyState::centered_in_with_config(
                vw,
                vh,
                cursor_pos.or(self.last_pane_cursor_pos),
                self.config.raw.magnify.default_zoom,
                (
                    self.config.raw.magnify.width,
                    self.config.raw.magnify.height,
                ),
                crate::pane::MagnifyLimits {
                    min_zoom: self.config.raw.magnify.min_zoom,
                    max_zoom: self.config.raw.magnify.max_zoom,
                    jitter_px: self.config.raw.magnify.jitter_px,
                    box_min: (
                        self.config.raw.magnify.box_min_width,
                        self.config.raw.magnify.box_min_height,
                    ),
                    box_max: (
                        self.config.raw.magnify.box_max_width,
                        self.config.raw.magnify.box_max_height,
                    ),
                },
            ));
            self.schedule_renders_for_slot(self.active_slot);
        }
    }

    pub(super) fn nudge_magnify(&mut self, dx: f32, dy: f32) {
        if self.mode != InputMode::Magnify {
            return;
        }
        let (vw, vh) = self.active_pane().last_viewport;
        let last_mouse = self.last_pane_cursor_pos.unwrap_or((vw * 0.5, vh * 0.5));
        if let Some(mag) = &mut self.magnify {
            mag.move_reticle(dx, dy, vw, vh, last_mouse);
        }
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub(super) fn resize_magnify(&mut self, dw: f32, dh: f32) {
        if let Some(mag) = &mut self.magnify {
            mag.resize_box(dw, dh);
        }
    }

    pub fn zoom_magnify(&mut self, zoom_in: bool) {
        let step = self.config.raw.magnify.zoom_step;
        if let Some(mag) = &mut self.magnify {
            mag.step_zoom_with_step(zoom_in, step);
        }
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub(super) fn enter_region_select(&mut self, pipe_name: Option<String>) {
        let pane_id = self.active_pane().id;
        self.mode = InputMode::RegionSelect;
        self.region_select = Some(RegionSelectState {
            pipe_name,
            pane_id,
            start_pos: None,
            cur_pos: None,
        });
    }

    pub(super) fn finish_region_select(
        &mut self,
        pane_id: PaneId,
        end_pos: (f32, f32),
    ) -> Vec<EngineEffect> {
        let effects = Vec::new();
        if let Some(reg) = &mut self.region_select {
            reg.cur_pos = Some(end_pos);
        }
        let reg_opt = self.region_select.take();
        self.exit_submode_to_base();

        let Some(reg) = reg_opt else {
            return effects;
        };
        let Some([x0, y0, w, h]) = reg.normalized_pane_rect() else {
            return effects;
        };
        if w <= 12.0 || h <= 12.0 {
            return effects;
        }
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return effects;
        };
        let Some((page_key, nx0, ny0)) = self.page_point_at_pane_pos(slot, (x0, y0)) else {
            return effects;
        };
        let bid = page_key.version.buffer_id;
        let page_idx = page_key.page;
        // The far corner may land in the page margin (or on the next page)
        // when the drag overshoots the page edge by a few px. Shrink the
        let mut end = (x0 + w, y0 + h);
        let mut resolved: Option<(f32, f32)> = None;
        for _ in 0..64 {
            match self.page_point_at_pane_pos(slot, end) {
                Some((key2, nx, ny)) if key2.version.buffer_id == bid && key2.page == page_idx => {
                    resolved = Some((nx, ny));
                    break;
                }
                _ => {
                    end = (x0 + (end.0 - x0) * 0.95, y0 + (end.1 - y0) * 0.95);
                }
            }
        }
        let Some((nx1, ny1)) = resolved else {
            self.push_toast(
                NotifySeverity::Warn,
                "Region select",
                "Drag must start and end on the same page",
            );
            return effects;
        };

        let Some(buf) = self.buffers.get(bid) else {
            return effects;
        };
        let path = buf.path.clone();
        let format = buf.format;
        let mu_idx = buf.mupdf_page_index(page_idx as usize);
        let epub_cfg = self.config.raw.epub.clone();

        match rasterize_page_region_png(
            &path,
            format,
            &epub_cfg,
            mu_idx,
            [nx0.min(nx1), ny0.min(ny1), nx0.max(nx1), ny0.max(ny1)],
            self.config.raw.render.region_copy_dpi,
            self.config.raw.render.region_copy_max_edge,
        ) {
            Ok(crop_path) => {
                let target_pipe = reg.pipe_name.or_else(|| {
                    if self.config.raw.pipes.contains_key("ocr") {
                        Some("ocr".to_owned())
                    } else if self.config.raw.pipes.len() == 1 {
                        self.config.raw.pipes.keys().next().cloned()
                    } else {
                        None
                    }
                });
                if let Some(pipe_name) = target_pipe {
                    self.launch_pipe(&pipe_name, Some(crop_path));
                } else {
                    self.push_toast(
                        NotifySeverity::Ok,
                        "Region captured",
                        crop_path.display().to_string(),
                    );
                }
            }
            Err(err) => {
                self.push_toast(NotifySeverity::Error, "Region crop failed", err.to_string());
            }
        }
        effects
    }

    pub(super) fn page_norm_rect_to_pane(
        &self,
        pane_id: PaneId,
        page_idx: u32,
        rect_norm: [f32; 4],
    ) -> Option<[f32; 4]> {
        let slot = self.slot_for_pane_id(pane_id)?;
        let pane = self.layout.active_pane(slot);
        let buf = self.buffers.get(pane.buffer_id?)?;
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let layout = compute_layout_with_metrics(
            buf,
            &view,
            pane.anchor,
            pane.just_jumped,
            vw,
            vh,
            self.layout_metrics(),
        );
        let (disp_sx, disp_sy) = crate::pane::effective_display_scroll(pane, &layout, vw, vh);
        for row in &layout.rows {
            for p in &row.pages {
                if p.page_idx == page_idx {
                    let px = p.doc_x - disp_sx;
                    let py = p.doc_y - disp_sy;
                    return Some([
                        px + rect_norm[0] * p.width_px,
                        py + rect_norm[1] * p.height_px,
                        (rect_norm[2] - rect_norm[0]) * p.width_px,
                        (rect_norm[3] - rect_norm[1]) * p.height_px,
                    ]);
                }
            }
        }
        None
    }

    pub fn open_link_peek_float(
        &mut self,
        pane_id: PaneId,
        link: &PageLink,
        anchor_pane_rect: [f32; 4],
        tier: FloatTier,
    ) {
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return;
        };
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let (target_page, norm_x, norm_y) = match &link.target {
            LinkTarget::Internal {
                page_idx,
                norm_x,
                norm_y,
            } => (*page_idx, norm_x.unwrap_or(0.5), norm_y.unwrap_or(0.5)),
            LinkTarget::External(_) => return,
        };

        self.hover_grace_seq += 1;
        let seq = self.hover_grace_seq;

        let payload = if buf.format == DocFormat::Epub
            && link.uri.contains('#')
            && let Some(text) = extract_epub_footnote(&buf.path, &link.uri)
        {
            FloatPayload::EpubFootnote {
                title: format!("Footnote · p.{}", target_page + 1),
                plain_text: text,
                target_page,
                norm_y,
                scroll_line: 0,
            }
        } else {
            let clamped = target_page.min(buf.page_count().saturating_sub(1) as u32);
            let sz = buf.page_sizes[clamped as usize];
            let view = pane.effective_view();
            let (vw, vh) = pane.last_viewport;
            let layout = compute_layout_with_metrics(
                buf,
                &view,
                pane.anchor,
                pane.just_jumped,
                vw,
                vh,
                self.layout_metrics(),
            );
            let bucket = quantize_zoom_bucket(layout.scale, self.scale_factor);
            let tile_id = TileId {
                buffer_id: buf.id,
                reload_epoch: buf.reload_epoch.0,
                page_idx: clamped,
                zoom_bucket: bucket,
            };
            if !self.tiles.contains(&tile_id) && !self.tile_failed_recently(&tile_id) {
                let (tw, th) = clamp_raster_dimensions(
                    sz.width,
                    sz.height,
                    layout.scale,
                    self.scale_factor,
                    self.config.raw.render.max_texture_edge,
                );
                let job = RenderPageJob {
                    pane_id,
                    tile_id,
                    path: buf.path.clone(),
                    format: buf.format,
                    mupdf_page_idx: buf.mupdf_page_index(clamped as usize),
                    target_w: tw,
                    target_h: th,
                };
                self.pool.mailbox().enqueue_single_visible(job);
            }
            FloatPayload::PdfLinkPeek {
                buffer_id: bid,
                target_page: clamped,
                norm_x,
                norm_y,
            }
        };

        let (pw, ph) = match payload {
            FloatPayload::PdfLinkPeek { .. } => (420.0, 240.0),
            FloatPayload::EpubFootnote { .. } => (440.0, 240.0),
            FloatPayload::PipeOutput { .. } => (520.0, 360.0),
            FloatPayload::SettingsMenu { .. } => (280.0, 420.0),
            FloatPayload::Dictionary { .. } => (
                self.config.raw.dict.float_max_width,
                self.config.raw.dict.float_max_height,
            ),
        };
        self.float = Some(FloatSurfaceState {
            pane_id,
            tier,
            anchor_pane_rect,
            preferred_w: pw,
            preferred_h: ph,
            hover_seq: seq,
            pointer_over_link: tier == FloatTier::Tier1Hover,
            pointer_over_card: false,
            payload,
        });
    }

    pub fn float_pointer_enter(&mut self) {
        if let Some(f) = &mut self.float {
            f.pointer_over_card = true;
            self.hover_grace_seq += 1;
            f.hover_seq = self.hover_grace_seq;
        }
    }

    pub fn float_pointer_exit(&mut self) -> Option<u64> {
        if let Some(f) = &mut self.float {
            f.pointer_over_card = false;
            if f.tier == FloatTier::Tier1Hover && !f.pointer_over_link {
                self.hover_grace_seq += 1;
                f.hover_seq = self.hover_grace_seq;
                return Some(f.hover_seq);
            }
        }
        None
    }

    pub fn on_hover_grace_timer(&mut self, seq: u64) {
        if let Some(f) = &self.float
            && f.tier == FloatTier::Tier1Hover
            && f.hover_seq == seq
            && !f.pointer_over_link
            && !f.pointer_over_card
        {
            self.float = None;
        }
    }

    pub fn promote_float_to_focused(&mut self) {
        if let Some(f) = &mut self.float {
            f.tier = FloatTier::Tier3Focused;
        }
    }

    pub fn handle_float_jump(&mut self) {
        let Some(f) = &self.float else {
            return;
        };
        let Some((page, ny)) = f.jump_target() else {
            // Q18: payloads without a jump target (e.g. `sys.pipe`
            // cards) are not dismissed by Enter.
            return;
        };
        let slot = self.slot_for_pane_id(f.pane_id).unwrap_or(self.active_slot);
        self.float = None;
        self.jump_to_page(slot, page, ny, true);
    }

    pub fn handle_float_yank(&mut self, effects: &mut Vec<EngineEffect>) {
        if let Some(f) = &self.float
            && let Some(txt) = f.yank_text()
        {
            self.record_yank(txt.clone());
            let yank_chars = txt.chars().count();
            effects.push(EngineEffect::CopyToClipboard(txt));
            self.push_toast(
                NotifySeverity::Ok,
                "Yanked float text",
                format!("{yank_chars} chars"),
            );
        }
    }

    pub fn selection_line_rects(&self, page_key: &crate::buffer::PageKey) -> Vec<[f32; 4]> {
        let page_idx = page_key.page;
        let Some(sel) = &self.selection else {
            return Vec::new();
        };
        if sel.version != page_key.version || sel.segment_range(page_idx).is_none() {
            return Vec::new();
        }
        if !sel.is_dragging && sel.anchor_idx == sel.head_idx {
            // Single click candidate before any drag movement; double-click/word could still be 1 char if 1-letter word.
        }
        self.text_cache
            .peek(page_key)
            .map(|text| sel.line_rects(page_idx, text))
            .unwrap_or_default()
    }

    pub fn link_rect_in_pane(&self, pane_id: PaneId, link: &PageLink) -> Option<[f32; 4]> {
        self.page_norm_rect_to_pane(pane_id, link.source_page, link.rect_norm)
    }
}
