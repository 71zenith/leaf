use super::*;

impl AppState {
    /// Apply one worker event; returns every effect it produced:
    /// tile evictions (lockstep GPU drops) plus any queued toasts.
    /// This is the single delivery channel — the UI never polls
    /// engine state to discover worker-originated notifications.
    pub fn handle_worker_event(&mut self, event: WorkerEvent) -> Vec<EngineEffect> {
        let evictions = self.handle_worker_event_inner(event);
        let mut effects: Vec<EngineEffect> = Vec::new();
        if !evictions.is_empty() {
            effects.push(EngineEffect::TileEvicted(evictions));
        }
        effects.extend(self.drain_pending_effects());
        effects
    }

    fn handle_worker_event_inner(&mut self, event: WorkerEvent) -> Vec<TileId> {
        match event {
            WorkerEvent::TileRendered {
                pane_id: _,
                tile_id,
                width,
                height,
                rgba,
            } => {
                // buffers.get on a stale slotmap id returns None, so
                // generation needs no separate check.
                let valid = self
                    .buffers
                    .get(tile_id.buffer_id)
                    .is_some_and(|b| b.reload_epoch.0 == tile_id.reload_epoch);
                if !valid {
                    return Vec::new();
                }
                // Drop rasters rendered against a stale page aspect
                // (in-flight when PageMeasured corrected the size):
                // the same TileId would otherwise keep the distortion.
                // 5% + min-size gate: legitimate rasters quantize the
                // aspect by a few % at small sizes; only gross (seed-
                // aspect) mismatches on real tiles are dropped.
                let aspect_stale = width.min(height) >= 32
                    && self
                        .buffers
                        .get(tile_id.buffer_id)
                        .and_then(|b| b.page_sizes.get(tile_id.page_idx as usize))
                        .is_some_and(|sz| {
                            let page_aspect = sz.width / sz.height.max(1.0);
                            let tile_aspect = width as f32 / (height as f32).max(1.0);
                            page_aspect > 0.0
                                && (tile_aspect - page_aspect).abs() / page_aspect > 0.05
                        });
                if aspect_stale {
                    // The app already GPU-uploaded this raster (it
                    // enqueues before the engine sees the event):
                    // queue its eviction or the texture leaks.
                    // Stamp the failed-tile suppression ONLY while the
                    // page is still unmeasured: a PageMeasured clears
                    // it when it lands. If measurement already landed
                    // (the common race — cheap measure beats slow
                    // raster), the re-render below uses the corrected
                    // size, so suppressing it would strand a blank
                    // page until the next user input.
                    self.tiles.note_external_upload(tile_id);
                    let unmeasured = self
                        .buffers
                        .get(tile_id.buffer_id)
                        .and_then(|b| b.page_sizes.get(tile_id.page_idx as usize))
                        .is_some_and(|sz| !sz.measured);
                    if unmeasured {
                        self.failed_tiles.insert(tile_id, Instant::now());
                    }
                    for pane in self.layout.iter() {
                        if pane.buffer_id == Some(tile_id.buffer_id) {
                            self.schedule_renders_for_pane(pane);
                        }
                    }
                    return self.tiles.take_evictions();
                }
                self.failed_tiles.remove(&tile_id);
                self.tiles.insert(tile_id, width, height, rgba);
                self.tiles.evict_older_epochs_for_page(
                    tile_id.buffer_id,
                    tile_id.page_idx,
                    tile_id.reload_epoch,
                );
                self.tiles.take_evictions()
            }
            WorkerEvent::PageMeasured {
                buffer_id,
                generation,
                reload_epoch,
                page_idx,
                size,
            } => {
                // A failed probe reports the unmeasured default: never
                // overwrite the seed with it, but do clear the
                // requested key so a later render pass retries.
                let page_key = crate::buffer::PageKey::new(
                    crate::buffer::BufferVersion::new(
                        buffer_id,
                        crate::buffer::ReloadEpoch(reload_epoch),
                    ),
                    page_idx as u32,
                );
                if !size.measured {
                    if let Ok(mut req) = self.measure_requested.lock() {
                        req.remove(&page_key);
                    }
                    if self.failed_measures.len() > 8192 {
                        self.failed_measures.clear();
                    }
                    self.failed_measures.insert(page_key, Instant::now());
                    return Vec::new();
                }
                self.failed_measures.remove(&page_key);
                if let Ok(mut req) = self.measure_requested.lock() {
                    req.remove(&page_key);
                }
                self.failed_tiles
                    .retain(|t, _| !(t.buffer_id == buffer_id && t.page_idx == page_idx as u32));
                let mut size_changed = false;
                let mut aspect_changed = false;
                if let Some(buf) = self.buffers.get_mut(buffer_id)
                    && buffer_generation(buf.id) == generation
                    && buf.reload_epoch.0 == reload_epoch
                    && let Some(slot) = buf.page_sizes.get_mut(page_idx)
                {
                    size_changed = slot.width != size.width || slot.height != size.height;
                    let old_aspect = slot.width / slot.height.max(1.0);
                    let new_aspect = size.width / size.height.max(1.0);
                    aspect_changed =
                        old_aspect > 0.0 && (new_aspect - old_aspect).abs() / old_aspect > 0.02;
                    *slot = size;
                    if size_changed {
                        buf.sizes_version = crate::buffer::next_sizes_version();
                    }
                }
                if aspect_changed {
                    // Cached rasters were resampled to the old aspect:
                    // the same TileId would keep the distortion forever.
                    self.tiles.evict_page(buffer_id, page_idx as u32);
                }
                if size_changed {
                    // T2: only panes showing this buffer need re-render.
                    // A buffer in no pane needs nothing scheduled at all
                    for pane in self.layout.iter() {
                        if pane.buffer_id == Some(buffer_id) {
                            self.schedule_renders_for_pane(pane);
                        }
                    }
                }
                self.tiles.take_evictions()
            }
            WorkerEvent::RenderFailed {
                pane_id: _,
                tile_id,
                error,
            } => {
                tracing::warn!(?tile_id, %error, "worker failed to rasterize page");
                if self.failed_tiles.len() > 8192 {
                    self.failed_tiles.clear();
                }
                self.failed_tiles.insert(tile_id, Instant::now());
                Vec::new()
            }
            WorkerEvent::SearchProgress {
                buffer_id,
                search_gen,
                reload_epoch,
                scanned_pages,
                total_pages,
                new_hits,
                done,
            } => {
                if search_gen != self.search.generation {
                    return Vec::new();
                }
                // Batches streamed by a pre-reload scan must never mix
                // into post-reload hits (positions refer to old content).
                if self
                    .buffers
                    .get(buffer_id)
                    .is_some_and(|b| b.reload_epoch.0 != reload_epoch)
                {
                    return Vec::new();
                }
                if self.search.buffer_id != Some(buffer_id) {
                    return Vec::new();
                }
                // Monotonic within a generation: the panic-path
                // synthetic event reports 0 and must not regress M/N.
                self.search.scanned_pages = scanned_pages.max(self.search.scanned_pages);
                self.search.total_pages = total_pages;
                self.search.done = done;
                let had_new_hits = !new_hits.is_empty();
                let hits_before = self.search.hits.len();
                self.search.append_streamed_hits(new_hits, done);
                if self.active_pane().buffer_id == Some(buffer_id) {
                    let (cur_p, cur_y, cur_x) = {
                        let pane = self.active_pane();
                        let (px, py) = self.page_norm_for_anchor(self.active_slot);
                        (pane.anchor.anchor_page, py, px)
                    };
                    if self.search.pending_jump {
                        let forward = !self.search.backward;
                        let ready = if forward {
                            done || self.search.hits.iter().any(|h| {
                                h.page_idx > cur_p
                                    || (h.page_idx == cur_p
                                        && (h.norm_y > cur_y
                                            || ((h.norm_y - cur_y).abs() <= 2e-3
                                                && h.norm_x >= cur_x)))
                            })
                        } else {
                            done || (scanned_pages > cur_p
                                && self
                                    .search
                                    .hits
                                    .iter()
                                    .any(|h| (h.page_idx, h.norm_y) < (cur_p, cur_y)))
                        };
                        if ready {
                            let wrap = self.config.raw.search.wrap;
                            if let Some((idx, _wrapped)) = self
                                .search
                                .step_relative_with_wrap(cur_p, cur_y, cur_x, forward, wrap)
                                && let Some(hit) = self.search.hits.get(idx).cloned()
                            {
                                self.jump_to_page_xy(
                                    self.active_slot,
                                    hit.page_idx,
                                    hit.norm_x,
                                    hit.norm_y,
                                    true,
                                );
                                self.search.pending_jump = false;
                            } else if done {
                                self.search.pending_jump = false;
                            }
                        }
                    } else if had_new_hits && self.search.active_hit.is_none() {
                        let _ = self.search.step_relative_with_wrap(
                            cur_p,
                            cur_y,
                            cur_x,
                            !self.search.backward,
                            self.config.raw.search.wrap,
                        );
                    }
                }
                // Q15: only clone the hits snapshot when a Search picker
                // is actually open, and even then only on `done` or when
                let refresh_picker = done || hits_before / 256 != self.search.hits.len() / 256;
                if refresh_picker && self.picker.as_ref().is_some_and(|p| p.source.is_search()) {
                    let header_note = self.search_picker_header_note();
                    let hits_snapshot = self.search.hits.clone();
                    if let Some(picker) = &mut self.picker {
                        picker.refresh_search_results(&hits_snapshot, header_note);
                    }
                }
                Vec::new()
            }
            WorkerEvent::SignalQuit => Vec::new(),
            WorkerEvent::FileChangedOnDisk(path) => {
                if let Some(bid) = self.buffers.find_by_canonical_path(&path)
                    && let Some(buf) = self.buffers.get(bid)
                {
                    self.pool.mailbox().enqueue_verify_reload(VerifyReloadJob {
                        buffer_id: bid,
                        generation: buffer_generation(bid),
                        expected_epoch: buf.reload_epoch.0,
                        seq: 0, // assigned by the mailbox at enqueue
                        path: buf.path.clone(),
                        format: buf.format,
                    });
                }
                Vec::new()
            }
            WorkerEvent::ReloadVerified {
                buffer_id,
                generation,
                expected_epoch,
                seq,
                snapshot,
            } => {
                // A newer verify (queued or in flight on another worker)
                // supersedes this snapshot: applying ours first would
                // bump the epoch and get the newer one rejected as
                // stale, sticking the buffer on old content.
                let newer_pending = self.pool.mailbox().has_newer_reload(buffer_id, seq);
                self.pool.mailbox().finish_reload(buffer_id, seq);
                if newer_pending {
                    return Vec::new();
                }
                let matches = self.buffers.get(buffer_id).is_some_and(|b| {
                    buffer_generation(b.id) == generation && b.reload_epoch.0 == expected_epoch
                });
                if !matches {
                    return Vec::new();
                }
                if let Some(new_epoch) = self.buffers.apply_reload_snapshot(buffer_id, snapshot) {
                    self.finish_buffer_reload(buffer_id, new_epoch, 0);
                }
                self.tiles.take_evictions()
            }
            WorkerEvent::DocumentOpened {
                slot,
                pane_id,
                path,
                request_seq,
                result,
            } => {
                let matches = self
                    .pending_open_by_pane
                    .get(&pane_id)
                    .is_some_and(|(seq, _, _)| *seq == request_seq);
                if !matches {
                    return Vec::new();
                }
                let (_, _, jump_origin) = self
                    .pending_open_by_pane
                    .remove(&pane_id)
                    .expect("checked pending open");
                let target_slot = self.slot_for_pane_id(pane_id).unwrap_or(slot);
                match result {
                    Ok(snapshot) => {
                        self.attach_snapshot_in_slot(path, snapshot, None, target_slot);
                        if let Some(origin) = jump_origin {
                            self.layout
                                .active_pane_mut(target_slot)
                                .jumplist
                                .push(origin);
                        }
                    }
                    Err(err) => {
                        self.push_toast(NotifySeverity::Error, "Open failed", err);
                    }
                }
                self.tiles.take_evictions()
            }
            WorkerEvent::PipeFinished {
                seq,
                name,
                title,
                output_mode,
                source_page,
                stdout_text,
                error_msg,
                temp_crop: _,
            } => {
                // Out-of-order completions: an older pipe finishing
                // after a newer one must not clear the newer pipe's
                // status or overwrite its result card.
                if seq != 0 && seq <= self.pipe_finished_seq {
                    return Vec::new();
                }
                if seq != 0 {
                    self.pipe_finished_seq = self.pipe_finished_seq.max(seq);
                }
                if self
                    .active_pipe
                    .as_ref()
                    .is_some_and(|(an, aseq)| *aseq == seq && *an == name)
                {
                    self.active_pipe = None;
                }
                if self
                    .active_pipe
                    .as_ref()
                    .is_some_and(|(_, aseq)| seq < *aseq)
                {
                    return Vec::new();
                }
                if let Some(err) = error_msg {
                    self.push_toast(NotifySeverity::Error, title, err);
                } else if let Some(stdout) = stdout_text {
                    match output_mode.as_str() {
                        "toast" => {
                            let summary: String =
                                stdout.lines().take(3).collect::<Vec<_>>().join(" ");
                            self.push_toast(NotifySeverity::Ok, title, summary);
                        }
                        "clipboard" | "replace" => {
                            self.record_yank(stdout.clone());
                            self.push_toast(
                                NotifySeverity::Ok,
                                title,
                                "Output copied to Yank Ring",
                            );
                        }
                        _ => {
                            let pane = self.active_pane();
                            let (vw, vh) = pane.last_viewport;
                            let lines: Vec<String> = stdout.lines().map(str::to_owned).collect();
                            self.float = Some(FloatSurfaceState {
                                pane_id: pane.id,
                                tier: FloatTier::Tier3Focused,
                                anchor_pane_rect: [vw * 0.5 - 240.0, vh * 0.2, 480.0, 20.0],
                                preferred_w: self.config.raw.floats.pipe_width,
                                preferred_h: 360.0,
                                hover_seq: self.hover_grace_seq,
                                pointer_over_link: false,
                                pointer_over_card: false,
                                payload: FloatPayload::PipeOutput {
                                    title,
                                    source_page,
                                    lines,
                                    scroll_line: 0,
                                    full_text: stdout,
                                },
                            });
                        }
                    }
                }
                Vec::new()
            }
            WorkerEvent::LibraryLoaded {
                pane_id,
                seq,
                calibre_books,
                error,
            } => {
                // Concurrent reloads may finish out of order: only the
                // newest snapshot applies.
                if seq < self.library_applied_seq {
                    return Vec::new();
                }
                self.library_applied_seq = seq;
                if let Some(err) = error {
                    // Transient query failure (locked db, flaky fs):
                    // keep the previously loaded books instead of
                    // wiping every Calibre section for the session.
                    self.push_toast(NotifySeverity::Warn, "Calibre query warning", err);
                    for pane in self.layout.iter_mut() {
                        if let Some(lib) = pane.library_mut() {
                            lib.loading = false;
                        }
                    }
                    for state in self.parked_libraries.values_mut() {
                        state.loading = false;
                    }
                    return Vec::new();
                }
                self.last_calibre_books = calibre_books;
                // Reload invalidates in-memory covers + failures: a
                // replaced cover.jpg must not serve the stale raster.
                self.invalidate_covers();
                let (items, sections) = build_library_items_and_sections(
                    self.last_calibre_books.clone(),
                    &self.saved_docs,
                    &self.analytics,
                );
                for pane in self.layout.iter_mut() {
                    if let Some(lib) = pane.library_mut() {
                        lib.set_data(items.clone(), sections.clone());
                    }
                }
                for state in self.parked_libraries.values_mut() {
                    state.set_data(items.clone(), sections.clone());
                }
                self.request_visible_covers_for_pane_id(pane_id);
                Vec::new()
            }
            WorkerEvent::CoverReady {
                generation,
                item_key,
                width,
                height,
                rgba,
            } => {
                if generation != self.cover_gen {
                    return Vec::new();
                }
                let _evicted = self.cover_cache.insert(
                    item_key,
                    CachedCover {
                        width,
                        height,
                        rgba,
                    },
                );
                Vec::new()
            }
            WorkerEvent::CoverFailed {
                generation,
                item_key,
            } => {
                if generation == self.cover_gen {
                    self.cover_cache.mark_failed(&item_key);
                }
                Vec::new()
            }
            WorkerEvent::ImageCopied {
                pane_id,
                version,
                result,
            } => {
                let current_version = self
                    .layout
                    .pane_by_id(pane_id)
                    .and_then(|p| p.buffer_id)
                    .and_then(|bid| self.buffers.get(bid))
                    .map(|b| b.version());
                if current_version != Some(version) {
                    self.push_toast(
                        NotifySeverity::Warn,
                        "Image copy failed",
                        "Document changed since the hint was shown",
                    );
                    return Vec::new();
                }
                match result {
                    Ok((rgba, width, height)) => {
                        self.push_toast(
                            NotifySeverity::Ok,
                            "Image copied",
                            "PNG image on clipboard",
                        );
                        self.pending_effects
                            .push(EngineEffect::CopyImageToClipboard {
                                rgba,
                                width,
                                height,
                            });
                        Vec::new()
                    }
                    Err(err) => {
                        self.push_toast(NotifySeverity::Warn, "Image copy failed", err);
                        Vec::new()
                    }
                }
            }
            WorkerEvent::DictImportFinished { results } => {
                self.dict_reader = DictReader::open_readonly(&self.xdg.dicts_db());
                for res in results {
                    match res {
                        Ok(summary) => {
                            self.push_toast(
                                NotifySeverity::Ok,
                                "Dictionary imported",
                                format!(
                                    "Imported \"{}\" ({} entries)",
                                    summary.title, summary.entry_count
                                ),
                            );
                        }
                        Err(err) => {
                            self.push_toast(NotifySeverity::Error, "Dict import failed", err);
                        }
                    }
                }
                Vec::new()
            }
        }
    }
}
