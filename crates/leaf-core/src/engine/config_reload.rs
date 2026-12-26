use super::*;

impl AppState {
    pub fn reload_config(&mut self) -> std::result::Result<(), String> {
        let new_cfg = match &self.config_source {
            ConfigSource::Xdg => Config::load_from_xdg(&self.xdg).map_err(|e| {
                tracing::error!(err = %e, "failed to reload XDG config");
                e.to_string()
            })?,
            ConfigSource::File(path) => Config::load_from_path(path).map_err(|e| {
                tracing::error!(path = %path.display(), err = %e, "failed to reload config file");
                e.to_string()
            })?,
            ConfigSource::NoConfig => Config::default(),
        };
        tracing::info!(source = ?self.config_source, "config reloaded");
        self.trie = KeyTrie::from_config(&new_cfg.raw);
        if let Some(pool) = &self.pool {
            pool.update_epub_config(new_cfg.raw.epub.clone());
        }
        let old_raw = std::mem::replace(&mut self.config, new_cfg).raw;
        self.search_whole_word = self.config.raw.search.whole_word;
        self.crop_margins = self.config.raw.view.crop_margins;
        self.sync_scroll = self.config.raw.view.sync_scroll;
        self.tts.stop_at_chapter_end = self.config.raw.tts.stop_at_chapter_end;
        self.toasts
            .set_max_items(crate::config::constants::TOAST_MAX_ITEMS);
        crate::buffer::set_epub_font_family(
            self.config
                .raw
                .epub
                .enabled
                .then(|| self.config.raw.epub.font_family.clone()),
        );

        // Re-evaluate [[rules]] base_view per pane, preserving live WindowOverrides.
        let pane_paths: Vec<(PaneId, Option<PathBuf>)> = self
            .layout
            .iter()
            .into_iter()
            .map(|p| (p.id, self.buffer_for_pane(p).map(|b| b.path.clone())))
            .collect();
        for (pid, path) in pane_paths {
            let base_view = self.config.view_settings_for_path(path.as_deref());
            if let Some(pane) = self.layout.pane_by_id_mut(pid) {
                pane.base_view = base_view;
                // Card width is captured at state creation; refresh it so reload applies.
                if let Some(lib) = pane.library_mut() {
                    lib.card_width = self.config.raw.calibre.card_width;
                }
            }
        }
        for state in self.parked_libraries.values_mut() {
            state.card_width = self.config.raw.calibre.card_width;
        }

        if self.config.raw.epub != old_raw.epub {
            self.reflow_open_epubs();
        }

        let (old_r, new_r) = (&old_raw.render, &self.config.raw.render);
        let restart_fields: Vec<&'static str> = [
            (
                new_r.worker_threads != old_r.worker_threads,
                "render.worker_threads",
            ),
            (
                new_r.vram_budget_mb != old_r.vram_budget_mb,
                "render.vram_budget_mb",
            ),
            (
                new_r.ram_budget_mb != old_r.ram_budget_mb,
                "render.ram_budget_mb",
            ),
            (
                self.config.raw.session.enabled != old_raw.session.enabled,
                "session.enabled",
            ),
        ]
        .into_iter()
        .filter_map(|(changed, name)| changed.then_some(name))
        .collect();
        if !restart_fields.is_empty() {
            tracing::warn!(fields = ?restart_fields, "config reload requires restart for fields");
            self.toast_info(
                "Restart required",
                format!("Restart needed for: {}", restart_fields.join(", ")),
            );
        }

        self.reload_discord_worker();
        self.schedule_all_pane_renders();

        // A changed Calibre path invalidates the book list; reload live and parked libraries.
        if self.config.raw.calibre.library_path != old_raw.calibre.library_path {
            self.last_calibre_books = Vec::new();
            self.invalidate_covers();
            let pane_ids: Vec<PaneId> = self
                .layout
                .iter()
                .into_iter()
                .filter(|p| p.library().is_some())
                .map(|p| p.id)
                .collect();
            if pane_ids.is_empty() {
                // Invalidate in-flight queries so they cannot resurrect books from the old path.
                self.library_reload_seq += 1;
                self.library_applied_seq = self.library_reload_seq;
            }
            for pid in pane_ids {
                self.reload_library_in_pane(pid);
            }
            for state in self.parked_libraries.values_mut() {
                state.loading = !self.config.raw.calibre.library_path.trim().is_empty();
            }
        }
        Ok(())
    }
}
