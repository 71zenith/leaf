use super::*;

impl AppState {
    pub fn enter_link_hints(&mut self, peek_only: bool) {
        let (pane_id, buffer_id, viewport_w, viewport_h) = {
            let p = self.active_pane();
            (p.id, p.buffer_id, p.last_viewport.0, p.last_viewport.1)
        };
        if let Some(lib) = self.active_pane().library() {
            let keys = lib.visible_item_keys(viewport_w, viewport_h);
            if keys.is_empty() {
                self.toast_info("No visible books", "No library items on screen to hint");
                return;
            }
            let labels =
                generate_hint_labels_with_alphabet(keys.len(), &self.config.raw.general.hint_chars);
            let dummy_ver = crate::buffer::BufferVersion::new(
                BufferId::default(),
                crate::buffer::ReloadEpoch(0),
            );
            let dummy_link = PageLink {
                rect_norm: [0.0; 4],
                source_page: 0,
                target: LinkTarget::Internal {
                    page_idx: 0,
                    norm_x: None,
                    norm_y: None,
                },
                uri: String::new(),
            };
            let items = keys
                .into_iter()
                .zip(labels)
                .map(|(key, label)| LinkHintItem {
                    label,
                    version: dummy_ver,
                    link: dummy_link.clone(),
                    pane_rect: [0.0; 4],
                    image_rect: None,
                    library_key: Some(key),
                })
                .collect();
            self.overlays.link_hints = Some(LinkHintState {
                pane_id,
                peek_only: false,
                typed: String::new(),
                items,
            });
            return;
        }
        let Some(buffer_id) = buffer_id else {
            self.toast_warn("No open buffer", "Open a document to follow links");
            return;
        };

        let visible_pages = {
            let Some(layout) = self.try_active_layout() else {
                return;
            };
            let mut pages = Vec::new();
            for row in layout.visible_rows_in_band(layout.scroll_y, layout.scroll_y + viewport_h) {
                for p in &row.pages {
                    let px = p.doc_x - layout.scroll_x;
                    let py = p.doc_y - layout.scroll_y;
                    if px + p.width_px >= 0.0
                        && px <= viewport_w
                        && py + p.height_px >= 0.0
                        && py <= viewport_h
                    {
                        pages.push((p.page_idx, px, py, p.width_px, p.height_px));
                    }
                }
            }
            pages
        };

        // Links and images share the hint alphabet: an image hint copies (follow)
        // or peeks (peek).
        let hint_version = self.buffers.get(buffer_id).map(|b| b.version()).unwrap_or(
            crate::buffer::BufferVersion::new(buffer_id, crate::buffer::ReloadEpoch(0)),
        );
        let mut candidates: Vec<(PageLink, [f32; 4], Option<[f32; 4]>)> = Vec::new();
        for (page_idx, px, py, page_w, page_h) in visible_pages {
            let page_key = crate::buffer::PageKey::new(hint_version, page_idx);
            let crop_uv = self.page_crop_uv_for_pane(self.active_pane(), &page_key);
            let links = self.ensure_page_links(buffer_id, page_idx).to_vec();
            for link in links {
                let r = Self::map_norm_rect_through_crop(link.rect_norm, crop_uv);
                let lx = px + r[0] * page_w;
                let ly = py + r[1] * page_h;
                let lw = ((r[2] - r[0]) * page_w).max(4.0);
                let lh = ((r[3] - r[1]) * page_h).max(4.0);
                if lx + lw >= 0.0 && lx <= viewport_w && ly + lh >= 0.0 && ly <= viewport_h {
                    candidates.push((link, [lx, ly, lw, lh], None));
                }
            }
            if let Some(images) = self.ensure_page_images(buffer_id, page_idx) {
                for rect in images.iter() {
                    let r = Self::map_norm_rect_through_crop(*rect, crop_uv);
                    let lx = px + r[0] * page_w;
                    let ly = py + r[1] * page_h;
                    let lw = ((r[2] - r[0]) * page_w).max(4.0);
                    let lh = ((r[3] - r[1]) * page_h).max(4.0);
                    if lx + lw >= 0.0 && lx <= viewport_w && ly + lh >= 0.0 && ly <= viewport_h {
                        let synthetic = PageLink {
                            rect_norm: *rect,
                            source_page: page_idx,
                            target: LinkTarget::Internal {
                                page_idx,
                                norm_x: Some((rect[0] + rect[2]) * 0.5),
                                norm_y: Some((rect[1] + rect[3]) * 0.5),
                            },
                            uri: String::new(),
                        };
                        candidates.push((synthetic, [lx, ly, lw, lh], Some(*rect)));
                    }
                }
            }
        }

        if candidates.is_empty() {
            self.toast_info(
                "No visible links or images",
                "No hyperlinks or images found on visible pages",
            );
            return;
        }

        let labels = generate_hint_labels_with_alphabet(
            candidates.len(),
            &self.config.raw.general.hint_chars,
        );
        let items = candidates
            .into_iter()
            .zip(labels)
            .map(|((link, pane_rect, image_rect), label)| LinkHintItem {
                label,
                version: hint_version,
                link,
                pane_rect,
                image_rect,
                library_key: None,
            })
            .collect();

        self.overlays.link_hints = Some(LinkHintState {
            pane_id,
            peek_only,
            typed: String::new(),
            items,
        });
        tracing::debug!(
            ?pane_id,
            peek_only,
            count = self
                .overlays
                .link_hints
                .as_ref()
                .map_or(0, |h| h.items.len()),
            "entered link hints mode"
        );
    }

    pub(super) fn on_link_hint_backspace(&mut self) {
        if let Some(hints) = &mut self.overlays.link_hints {
            hints.typed.pop();
        }
    }

    pub(super) fn on_link_hint_char(&mut self, ch: char) {
        let Some(hints) = &mut self.overlays.link_hints else {
            self.exit_submode_to_base();
            return;
        };
        let mut next_typed = hints.typed.clone();
        next_typed.push(ch);
        if !hints.has_prefix(&next_typed) {
            return;
        }
        hints.typed = next_typed;
        let Some(matched) = hints.exact_match(&hints.typed).cloned() else {
            return;
        };

        let pane_id = hints.pane_id;
        let peek_only = hints.peek_only;
        let image_rect = matched.image_rect;
        let library_key = matched.library_key.clone();
        self.exit_submode_to_base();

        if let Some(key) = library_key {
            self.open_library_item_by_key(&key, false);
            return;
        }

        if let Some(rect) = image_rect {
            if peek_only {
                self.open_link_peek_float(
                    pane_id,
                    &matched.link,
                    matched.pane_rect,
                    FloatTier::Focused,
                );
                if let Some(slot) = self.slot_for_pane_id(pane_id) {
                    self.schedule_renders_for_slot(slot);
                }
                return;
            }
            // Follow on an image hint copies the image (RGBA to clipboard). Rasterization
            // runs on a helper thread; ImageCopied is version-checked so a reload can't apply it.
            let page = matched.link.source_page;
            let version = matched.version;
            let Some(buffer_id) = self.layout.pane_by_id(pane_id).and_then(|p| p.buffer_id) else {
                return;
            };
            let Some(buffer) = self.buffers.get(buffer_id) else {
                return;
            };
            if buffer.version() != version {
                self.toast_warn(
                    "Image copy failed",
                    "Document changed since the hint was shown",
                );
                return;
            }
            let path = buffer.path.clone();
            let format = buffer.format;
            let epub_cfg = self.config.raw.epub.clone();
            let passwords = self.passwords.store.clone();
            let mu_idx = buffer.mupdf_page_index(page as usize);
            let region_copy_dpi = crate::config::constants::REGION_COPY_DPI;
            let region_copy_max_edge = crate::config::constants::REGION_COPY_MAX_EDGE;
            let tx = self.worker_events_tx.clone();
            let spawn_result = std::thread::Builder::new()
                .name("leaf-image-copy".to_owned())
                .spawn(move || {
                    let result = crate::pipe::rasterize_page_region_rgba(
                        &path,
                        format,
                        &epub_cfg,
                        &passwords,
                        mu_idx,
                        rect,
                        region_copy_dpi,
                        region_copy_max_edge,
                    )
                    .map(|(rgba, w, h)| (std::sync::Arc::from(rgba), w, h))
                    .map_err(|e| e.to_string());
                    crate::render::pool::send_event(
                        &tx,
                        WorkerEvent::ImageCopied {
                            pane_id,
                            version,
                            result,
                        },
                    );
                });
            if let Err(err) = spawn_result {
                tracing::error!(?pane_id, page = page + 1, %err, "failed to spawn image copy thread");
                self.toast_warn(
                    "Image copy failed",
                    "Could not start the image rasterizer thread",
                );
            }
            return;
        }

        if peek_only {
            let is_internal = matches!(matched.link.target, LinkTarget::Internal { .. });
            self.peek_link(
                pane_id,
                &matched.link,
                matched.pane_rect,
                FloatTier::Focused,
            );
            if is_internal && let Some(slot) = self.slot_for_pane_id(pane_id) {
                self.schedule_renders_for_slot(slot);
            }
        } else {
            match matched.link.target {
                LinkTarget::External(url) => {
                    self.launch_external_url(&url);
                }
                internal @ LinkTarget::Internal { .. } => {
                    if let Some(slot) = self.slot_for_pane_id(pane_id) {
                        self.follow_link_target(slot, internal);
                    }
                }
            }
        }
    }
}
