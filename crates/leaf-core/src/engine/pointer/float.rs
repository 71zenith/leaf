use super::super::*;

impl AppState {
    pub(in crate::engine) fn open_centered_text_card(
        &mut self,
        title: String,
        full_text: String,
        preferred_w: f32,
        preferred_h: f32,
    ) {
        let pane = self.active_pane();
        let (viewport_w, viewport_h) = pane.last_viewport;
        let lines: Vec<String> = full_text.lines().map(str::to_owned).collect();
        tracing::debug!(pane_id = ?pane.id, title = %title, lines = lines.len(), "opening centered text card float");
        self.overlays.float = Some(FloatSurfaceState {
            pane_id: pane.id,
            tier: FloatTier::Focused,
            anchor_pane_rect: [
                ((viewport_w - preferred_w).max(16.0)) * 0.5,
                (viewport_h * 0.25).max(16.0),
                preferred_w,
                20.0,
            ],
            preferred_w,
            preferred_h,
            hover_seq: self.overlays.hover_grace_seq,
            pointer_over_link: false,
            pointer_over_card: false,
            payload: FloatPayload::TextCard {
                title,
                lines,
                full_text,
                scroll_line: 0,
                visible_lines: crate::float::FLOAT_VISIBLE_PIPE_LINES,
                jump_target: None,
                dismiss_on_unhandled: false,
            },
        });
    }

    /// Peek the link/image under the cursor (Tier-1 hover float;
    /// external links toast their URL). Returns true when handled.
    pub(super) fn peek_link_or_image_at(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) -> bool {
        if let Some(link) = self.link_at_pane_pos(pane_id, pane_pos) {
            let anchor = self.link_rect_in_pane(pane_id, &link).unwrap_or([
                pane_pos.0,
                pane_pos.1,
                crate::config::constants::FLOAT_PEEK_ANCHOR_WIDTH,
                crate::config::constants::FLOAT_PEEK_ANCHOR_HEIGHT,
            ]);
            self.peek_link(pane_id, &link, anchor, FloatTier::Hover);
            return true;
        }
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
                crate::config::constants::FLOAT_PEEK_ANCHOR_WIDTH,
                crate::config::constants::FLOAT_PEEK_ANCHOR_HEIGHT,
            ]);
            self.open_link_peek_float(pane_id, &synthetic, anchor, FloatTier::Hover);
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
                self.overlays.float = None;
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
                self.toast_info("External link URL", url.clone());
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
        let layout = self.try_layout_for(slot)?;
        let pane = self.layout.active_pane(slot);
        let (viewport_w, viewport_h) = pane.last_viewport;
        let (display_scroll_x, display_scroll_y) =
            crate::pane::effective_display_scroll(pane, &layout, viewport_w, viewport_h);
        let p = layout.find_page(page_idx)?;
        let buffer_id = pane.buffer_id?;
        let buffer = self.buffers.get(buffer_id)?;
        let crop_uv = self.page_crop_uv(&buffer.page_key(page_idx));
        let r = Self::map_norm_rect_through_crop(rect_norm, crop_uv);
        let px = p.doc_x - display_scroll_x;
        let py = p.doc_y - display_scroll_y;
        Some([
            px + r[0] * p.width_px,
            py + r[1] * p.height_px,
            (r[2] - r[0]) * p.width_px,
            (r[3] - r[1]) * p.height_px,
        ])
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

        self.overlays.hover_grace_seq += 1;
        let seq = self.overlays.hover_grace_seq;

        let payload = if buffer.format == DocFormat::Epub
            && link.uri.contains('#')
            && let Some(text) = extract_epub_footnote(&buffer.path, &link.uri)
        {
            let lines = text.lines().map(str::to_owned).collect();
            FloatPayload::TextCard {
                title: format!("Footnote · p.{}", target_page + 1),
                lines,
                full_text: text,
                scroll_line: 0,
                visible_lines: crate::float::FLOAT_VISIBLE_FOOTNOTE_LINES,
                jump_target: Some((target_page, norm_y)),
                dismiss_on_unhandled: true,
            }
        } else {
            let clamped_page = clamp_page(target_page, buffer);
            let Some(&sz) = buffer.page_sizes.get(clamped_page as usize) else {
                return;
            };
            let Some(layout) = self.try_layout_for(slot) else {
                return;
            };
            let bucket = quantize_zoom_bucket(layout.scale, self.flags.scale_factor);
            let tile_id = TileId {
                buffer_id: buffer.id,
                reload_epoch: buffer.reload_epoch,
                page_idx: clamped_page,
                zoom_bucket: bucket,
            };
            if !self.render.tiles.contains(&tile_id) && !self.tile_failed_recently(&tile_id) {
                let (tw, th) = clamp_raster_dimensions(
                    sz.width,
                    sz.height,
                    layout.scale,
                    self.flags.scale_factor,
                    crate::config::constants::MAX_TEXTURE_EDGE,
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
                self.tile_requests.enqueue_single_visible(job);
            }
            FloatPayload::PdfLinkPeek {
                buffer_id,
                target_page: clamped_page,
                norm_x,
                norm_y,
                zoom_h: 0.20,
            }
        };

        let (pw, ph) = match payload {
            FloatPayload::PdfLinkPeek { .. } => (
                crate::config::constants::FLOAT_PEEK_LINK_WIDTH,
                crate::config::constants::FLOAT_PEEK_LINK_HEIGHT,
            ),
            FloatPayload::TextCard {
                jump_target: Some(_),
                ..
            } => (
                crate::config::constants::FLOAT_PEEK_FOOTNOTE_WIDTH,
                crate::config::constants::FLOAT_PEEK_FOOTNOTE_HEIGHT,
            ),
            FloatPayload::TextCard { .. } => (
                crate::config::constants::FLOAT_PIPE_WIDTH,
                crate::config::constants::FLOAT_PIPE_HEIGHT,
            ),
            FloatPayload::SettingsMenu { .. } => (
                crate::config::constants::FLOAT_SETTINGS_WIDTH,
                crate::config::constants::FLOAT_SETTINGS_HEIGHT,
            ),
            FloatPayload::StatsCard { .. } => (360.0, 360.0),
            FloatPayload::Dictionary { .. } => (
                crate::config::constants::DICT_FLOAT_MAX_WIDTH,
                crate::config::constants::DICT_FLOAT_MAX_HEIGHT,
            ),
        };
        tracing::trace!(?pane_id, ?tier, target_page, "opening link peek float");
        self.overlays.float = Some(FloatSurfaceState {
            pane_id,
            tier,
            anchor_pane_rect,
            preferred_w: pw,
            preferred_h: ph,
            hover_seq: seq,
            pointer_over_link: tier == FloatTier::Hover,
            pointer_over_card: false,
            payload,
        });
    }

    pub fn float_pointer_enter(&mut self) {
        if let Some(f) = &mut self.overlays.float {
            f.pointer_over_card = true;
            self.overlays.hover_grace_seq += 1;
            f.hover_seq = self.overlays.hover_grace_seq;
        }
    }

    pub fn float_pointer_exit(&mut self) {
        if let Some(f) = &mut self.overlays.float {
            f.pointer_over_card = false;
            if f.tier == FloatTier::Hover && !f.pointer_over_link {
                self.overlays.hover_grace_seq += 1;
                f.hover_seq = self.overlays.hover_grace_seq;
                self.pending_effects
                    .push(EngineEffect::StartHoverGraceTimer(f.hover_seq));
            }
        }
    }

    /// Clicking an already-focused link peek jumps to its target;
    /// otherwise promote the float to focused.
    pub fn on_float_click(&mut self) {
        let peek_focused = self
            .overlays
            .float
            .as_ref()
            .is_some_and(|f| f.tier == FloatTier::Focused && f.jump_target().is_some());
        if peek_focused {
            self.handle_float_jump();
        } else {
            self.promote_float_to_focused();
        }
    }

    pub fn on_hover_grace_timer(&mut self, seq: u64) {
        if let Some(f) = &self.overlays.float
            && f.tier == FloatTier::Hover
            && f.hover_seq == seq
            && !f.pointer_over_link
            && !f.pointer_over_card
        {
            self.overlays.float = None;
        }
    }

    pub fn promote_float_to_focused(&mut self) {
        if let Some(f) = &mut self.overlays.float {
            tracing::trace!(pane_id = ?f.pane_id, "promoted float to focused");
            f.tier = FloatTier::Focused;
        }
    }

    pub fn handle_float_jump(&mut self) {
        let Some(f) = &self.overlays.float else {
            return;
        };
        let Some((page, ny)) = f.jump_target() else {
            // Payloads without a jump target (e.g. `sys.pipe` cards) are not
            // dismissed by Enter.
            return;
        };
        let slot = self.slot_for_pane_id(f.pane_id).unwrap_or(self.active_slot);
        self.overlays.float = None;
        self.jump_to_page(slot, page, ny, true);
    }

    pub(in crate::engine) fn handle_float_yank(&mut self) {
        if let Some(f) = &self.overlays.float
            && let Some(txt) = f.yank_text()
        {
            let mut effects = Vec::new();
            let yank_chars = self.yank_to_clipboard(txt, &mut effects);
            self.pending_effects.extend(effects);
            self.toast_ok("Yanked float text", format!("{yank_chars} chars"));
        }
    }

    /// Pointer left the window or it lost focus: clear hover state and
    /// schedule the Tier-1 hover grace timer.
    pub fn on_pointer_left(&mut self) {
        self.clear_hovered_link();
        if let Some(f) = &mut self.overlays.float
            && f.tier == FloatTier::Hover
        {
            f.pointer_over_link = false;
        }
        self.float_pointer_exit();
    }

    /// Resolve the best cached tile and page aspect ratio for an active
    /// `PdfLinkPeek` float on `pane`.
    pub fn peek_float_tile(
        &self,
        pane: &Pane,
        doc_layout: Option<&ComputedLayout>,
    ) -> (Option<crate::render::TileId>, Option<f32>) {
        let Some(f) = &self.overlays.float else {
            return (None, None);
        };
        let FloatPayload::PdfLinkPeek {
            buffer_id,
            target_page,
            ..
        } = &f.payload
        else {
            return (None, None);
        };
        let Some(target_buffer) = self.buffers.get(*buffer_id) else {
            return (None, None);
        };
        let aspect = target_buffer
            .page_sizes
            .get(*target_page as usize)
            .map(|s| s.width / s.height.max(1.0));
        let scale = if Some(target_buffer.id) == pane.buffer_id {
            doc_layout.map(|l| l.scale).unwrap_or(1.0)
        } else {
            crate::pane::compute_layout_with_metrics(
                target_buffer,
                &pane.effective_view(),
                pane.anchor,
                pane.just_jumped,
                pane.last_viewport.0,
                pane.last_viewport.1,
                self.layout_metrics(),
            )
            .scale
        };
        let bucket = crate::pane::quantize_zoom_bucket(scale, self.flags.scale_factor);
        let tile_id = self.render.tiles.best_available_with_epoch_fallback_cached(
            target_buffer.id,
            target_buffer.reload_epoch,
            *target_page,
            bucket,
        );
        (tile_id, aspect)
    }

    pub fn link_rect_in_pane(&self, pane_id: PaneId, link: &PageLink) -> Option<[f32; 4]> {
        self.page_norm_rect_to_pane(pane_id, link.source_page, link.rect_norm)
    }
}
