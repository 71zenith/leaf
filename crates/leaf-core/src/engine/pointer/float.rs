use super::super::*;

impl AppState {
    /// Peek the link/image under the cursor (Tier-1 hover float;
    /// external links toast their URL). Returns true when handled.
    pub(super) fn peek_link_or_image_at(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) -> bool {
        if let Some(link) = self.link_at_pane_pos(pane_id, pane_pos) {
            let anchor = self.link_rect_in_pane(pane_id, &link).unwrap_or([
                pane_pos.0,
                pane_pos.1,
                self.config.raw.floats.peek_anchor_width,
                self.config.raw.floats.peek_anchor_height,
            ]);
            self.peek_link(pane_id, &link, anchor, FloatTier::Tier1Hover);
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
            let anchor = self.link_rect_in_pane(pane_id, &synthetic).unwrap_or([
                pane_pos.0,
                pane_pos.1,
                self.config.raw.floats.peek_anchor_width,
                self.config.raw.floats.peek_anchor_height,
            ]);
            self.open_link_peek_float(pane_id, &synthetic, anchor, FloatTier::Tier1Hover);
            return true;
        }
        false
    }

    /// Follow the link under the cursor (external launch / internal
    /// jump). No-op when there is no link.
    pub(super) fn follow_link_at(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) {
        if let Some(link) = self.link_at_pane_pos(pane_id, pane_pos)
            && let Some(slot) = self.slot_for_pane_id(pane_id)
        {
            self.follow_link_target(slot, link.target);
        }
    }

    /// Follow a resolved link target: launch external URLs, jump to
    /// internal destinations (closing any peek float).
    pub(in crate::engine) fn follow_link_target(&mut self, slot: SplitSlot, target: LinkTarget) {
        match target {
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

    /// Peek a resolved link: open the peek float for internal
    /// targets, toast the URL for external ones.
    pub(in crate::engine) fn peek_link(
        &mut self,
        pane_id: PaneId,
        link: &PageLink,
        anchor_pane_rect: [f32; 4],
        tier: FloatTier,
    ) {
        match &link.target {
            LinkTarget::Internal { .. } => {
                self.open_link_peek_float(pane_id, link, anchor_pane_rect, tier);
            }
            LinkTarget::External(url) => {
                self.push_toast(NotifySeverity::Info, "External link URL", url.clone());
            }
        }
    }

    pub(in crate::engine) fn page_norm_rect_to_pane(
        &self,
        pane_id: PaneId,
        page_idx: u32,
        rect_norm: [f32; 4],
    ) -> Option<[f32; 4]> {
        let slot = self.slot_for_pane_id(pane_id)?;
        let pane = self.layout.active_pane(slot);
        let buffer = self.buffers.get(pane.buffer_id?)?;
        let view = pane.effective_view();
        let (viewport_w, viewport_h) = pane.last_viewport;
        let layout = compute_layout_with_metrics(
            buffer,
            &view,
            pane.anchor,
            pane.just_jumped,
            viewport_w,
            viewport_h,
            self.layout_metrics(),
        );
        let (display_scroll_x, display_scroll_y) =
            crate::pane::effective_display_scroll(pane, &layout, viewport_w, viewport_h);
        for row in &layout.rows {
            for p in &row.pages {
                if p.page_idx == page_idx {
                    let px = p.doc_x - display_scroll_x;
                    let py = p.doc_y - display_scroll_y;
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
        let Some(buffer_id) = pane.buffer_id else {
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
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

        let payload = if buffer.format == DocFormat::Epub
            && link.uri.contains('#')
            && let Some(text) = extract_epub_footnote(&buffer.path, &link.uri)
        {
            FloatPayload::EpubFootnote {
                title: format!("Footnote · p.{}", target_page + 1),
                plain_text: text,
                target_page,
                norm_y,
                scroll_line: 0,
            }
        } else {
            let clamped_page = clamp_page(target_page, buffer);
            let sz = buffer.page_sizes[clamped_page as usize];
            let view = pane.effective_view();
            let (viewport_w, viewport_h) = pane.last_viewport;
            let layout = compute_layout_with_metrics(
                buffer,
                &view,
                pane.anchor,
                pane.just_jumped,
                viewport_w,
                viewport_h,
                self.layout_metrics(),
            );
            let bucket = quantize_zoom_bucket(layout.scale, self.scale_factor);
            let tile_id = TileId {
                buffer_id: buffer.id,
                reload_epoch: buffer.reload_epoch,
                page_idx: clamped_page,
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
                    path: buffer.path.clone(),
                    format: buffer.format,
                    mupdf_page_idx: buffer.mupdf_page_index(clamped_page as usize),
                    target_w: tw,
                    target_h: th,
                };
                self.pool.mailbox().enqueue_single_visible(job);
            }
            FloatPayload::PdfLinkPeek {
                buffer_id,
                target_page: clamped_page,
                norm_x,
                norm_y,
            }
        };

        let (pw, ph) = match payload {
            FloatPayload::PdfLinkPeek { .. } => (
                self.config.raw.floats.peek_link_width,
                self.config.raw.floats.peek_link_height,
            ),
            FloatPayload::EpubFootnote { .. } => (
                self.config.raw.floats.peek_footnote_width,
                self.config.raw.floats.peek_footnote_height,
            ),
            FloatPayload::PipeOutput { .. } => (
                self.config.raw.floats.pipe_width,
                self.config.raw.floats.pipe_height,
            ),
            FloatPayload::SettingsMenu { .. } => (
                self.config.raw.floats.settings_width,
                self.config.raw.floats.settings_height,
            ),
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
            let yank_chars = self.yank_to_clipboard(txt, effects);
            self.push_toast(
                NotifySeverity::Ok,
                "Yanked float text",
                format!("{yank_chars} chars"),
            );
        }
    }

    pub fn link_rect_in_pane(&self, pane_id: PaneId, link: &PageLink) -> Option<[f32; 4]> {
        self.page_norm_rect_to_pane(pane_id, link.source_page, link.rect_norm)
    }
}
