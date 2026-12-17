use super::*;

impl AppState {
    pub(super) fn finish_buffer_reload(
        &mut self,
        buffer_id: BufferId,
        new_epoch: crate::buffer::ReloadEpoch,
        old_page_count: usize,
    ) {
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return;
        };
        let page_count = buffer.page_count().max(1);
        let last_page = last_page_index(buffer);
        let generation = buffer_generation(buffer.id);
        let path = buffer.path.clone();
        let format = buffer.format;
        let unmeasured: Vec<(usize, usize)> = buffer
            .page_sizes
            .iter()
            .enumerate()
            .filter(|&(_, sz)| !sz.measured)
            .map(|(lp, _)| (lp, buffer.mupdf_page_index(lp)))
            .collect();

        if let Some(mailbox) = self.worker_mailbox() {
            mailbox.set_buffer_epoch(buffer_id, new_epoch);
        }
        self.prune_versions(buffer_id, new_epoch);
        // NOTE: stale-epoch tiles are deliberately NOT bulk-evicted here —
        // they are the zero-flicker fallback until their new-epoch
        // replacements land.
        self.prune_inactive_main_docs();
        if self
            .selection
            .as_ref()
            .is_some_and(|s| s.version.buffer_id == buffer_id && s.version.epoch != new_epoch)
        {
            self.selection = None;
        }
        // Visual/hints carry no epoch of their own: drop them on
        // reload so stale indices/rects can't act on new content.
        if self
            .visual
            .as_ref()
            .is_some_and(|v| v.buffer_id == buffer_id)
        {
            self.visual = None;
        }
        if self.link_hints.as_ref().is_some_and(|h| {
            h.items
                .first()
                .is_some_and(|i| i.version.buffer_id == buffer_id && i.version.epoch != new_epoch)
        }) {
            self.link_hints = None;
        }
        if self.float.as_ref().is_some_and(|f| {
            matches!(f.payload, FloatPayload::Dictionary { .. })
                && self.layout.pane_by_id(f.pane_id).and_then(|p| p.buffer_id) == Some(buffer_id)
        }) {
            self.float = None;
        }
        if self
            .last_dict_scan
            .as_ref()
            .is_some_and(|(entry_buffer_id, _, _)| *entry_buffer_id == buffer_id)
        {
            self.last_dict_scan = None;
        }
        self.hovered_link = None;
        if self.active_pane().buffer_id == Some(buffer_id)
            || self.search.buffer_id == Some(buffer_id)
        {
            // Hits/rects are epoch-specific: clear when the reloaded
            // buffer is the one being searched, whichever pane is
            // active (in-flight batches also die on the epoch check).
            self.clear_search();
        }

        // Per-pane proportional reflow targets, computed in PAGE
        // space (anchor fractions are row-relative; dual-spread
        // anchors would otherwise double-apply slot offsets).
        let mut reflow_targets: std::collections::HashMap<PaneId, (u32, f32, f32)> =
            std::collections::HashMap::new();
        if old_page_count > 0 {
            let pane_ids: Vec<PaneId> = self
                .layout
                .iter()
                .iter()
                .filter(|p| p.buffer_id == Some(buffer_id))
                .map(|p| p.id)
                .collect();
            for pid in pane_ids {
                let Some(slot) = self.slot_for_pane_id(pid) else {
                    continue;
                };
                let pane = self.layout.active_pane(slot);
                let (page_x, page_y) = self.page_norm_for_anchor(slot);
                let frac = (pane.anchor.anchor_page as f32 + page_y) / old_page_count as f32;
                let f = frac.clamp(0.0, 0.9999) * page_count as f32;
                let target_p = (f.floor() as u32).min(last_page);
                let (row_x, row_y) =
                    self.row_norm_for_page(slot, target_p, page_x, f.fract().clamp(0.0, 1.0));
                reflow_targets.insert(pid, (target_p, row_x, row_y));
            }
        }
        for pane in self.layout.iter_mut() {
            if pane.buffer_id == Some(buffer_id) {
                if let Some(&(target_p, row_x, row_y)) = reflow_targets.get(&pane.id) {
                    pane.active_page = target_p;
                    pane.anchor = ScrollAnchor {
                        anchor_page: target_p,
                        norm_y: row_y,
                        norm_x: row_x,
                    };
                    pane.just_jumped = true;
                } else {
                    pane.active_page = pane.active_page.min(last_page);
                    pane.anchor.anchor_page = pane.anchor.anchor_page.min(last_page);
                }
            }
        }

        if !unmeasured.is_empty() {
            let keep: std::collections::HashSet<usize> = self
                .capped_measure_pages(
                    buffer_id,
                    &unmeasured.iter().map(|(lp, _)| *lp).collect::<Vec<_>>(),
                )
                .into_iter()
                .collect();
            let jobs: Vec<MeasurePageJob> = unmeasured
                .into_iter()
                .filter(|(lp, _)| keep.contains(lp))
                .map(|(lp, mu)| MeasurePageJob {
                    buffer_id,
                    generation,
                    reload_epoch: new_epoch,
                    path: path.clone(),
                    format,
                    logical_page: lp,
                    mupdf_page_idx: mu,
                })
                .collect();
            self.enqueue_measure_jobs(jobs);
        }
        self.schedule_all_pane_renders();
        self.refresh_selection_or_search_flag();
    }

    pub(super) fn reflow_open_epubs(&mut self) {
        if let Some(pool) = &self.pool {
            pool.update_epub_config(self.config.raw.epub.clone());
        }
        let epub_cfg = self.config.raw.epub.clone();
        let all_ids = self.buffers.mru_ids().to_vec();
        for buffer_id in all_ids {
            let Some(buffer) = self.buffers.get(buffer_id) else {
                continue;
            };
            if buffer.format != DocFormat::Epub {
                continue;
            }
            let path = buffer.path.clone();
            let old_count = buffer.page_count().max(1);

            match open_mupdf_document(&path, &epub_cfg) {
                Ok((doc, snapshot)) => {
                    if let Some(new_epoch) = self.buffers.apply_reload_snapshot(buffer_id, snapshot)
                    {
                        self.main_docs
                            .insert(BufferVersion::new(buffer_id, new_epoch), doc);
                        self.finish_buffer_reload(buffer_id, new_epoch, old_count);
                    }
                }
                Err(err) => {
                    self.push_toast(NotifySeverity::Error, "EPUB reflow failed", err.to_string());
                }
            }
        }
    }

    /// Drop cached work for `buffer_id` that belongs to an older
    /// `new_epoch`. Every version-keyed cache is listed here, so a new
    /// cache cannot be forgotten on reload. Tiles are excluded on
    /// purpose (see `finish_buffer_reload`).
    fn prune_versions(&mut self, buffer_id: BufferId, new_epoch: crate::buffer::ReloadEpoch) {
        self.measure_requested_set()
            .retain(|key| version_survives_reload(&key.version, buffer_id, new_epoch));
        self.failed_measures
            .retain(|key, _| version_survives_reload(&key.version, buffer_id, new_epoch));
        self.text_cache
            .retain(|key, _| version_survives_reload(&key.version, buffer_id, new_epoch));
        self.image_cache
            .retain(|key, _| version_survives_reload(&key.version, buffer_id, new_epoch));
        self.link_cache
            .retain(|key, _| version_survives_reload(&key.version, buffer_id, new_epoch));
        self.main_docs
            .retain(|v, _| version_survives_reload(v, buffer_id, new_epoch));
    }
}
