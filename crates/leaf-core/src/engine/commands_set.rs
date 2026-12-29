use super::*;

impl AppState {
    fn apply_epub_font_setting(&mut self) {
        let fam = self
            .config
            .raw
            .epub
            .enabled
            .then(|| self.config.raw.epub.font_family.clone());
        crate::buffer::set_epub_font_family(fam);
        self.reflow_open_epubs();
    }

    pub(super) fn execute_view_set(&mut self, args: &[String]) {
        if args.len() < 2 {
            self.toast_warn(
                "Usage: :set <key> <value>",
                crate::config::set::SET_KEYS_HELP,
            );
            return;
        }
        let key = args[0].as_str();
        let values = &args[1..];
        tracing::info!(key, val = values[0].as_str(), "applying :set option");
        let mut overrides = self.active_pane().overrides;
        let out = match crate::config::set::apply_set(
            &mut self.config.raw,
            &mut overrides,
            key,
            values,
        ) {
            Ok(out) => out,
            Err(err) => {
                tracing::warn!(
                    key,
                    val = values[0].as_str(),
                    title = err.title,
                    "invalid :set option"
                );
                self.toast_warn(err.title, err.message);
                return;
            }
        };
        let pane = self.active_pane_mut();
        pane.overrides = overrides;
        if out.reset_norm_x {
            pane.anchor.norm_x = 0.0;
        }
        if out.stop_smooth_scroll {
            pane.stop_smooth_scroll();
        }
        if let Some(zen) = out.set_zen {
            self.flags.zen_mode = zen;
        }
        if let Some(sync) = out.set_sync_scroll {
            self.flags.sync_scroll = sync;
        }
        if let Some(whole) = out.set_whole_word {
            self.sel_vis.search_whole_word = whole;
        }
        if out.sync_scroll_step {
            let step_px = self.config.raw.view.scroll_step_px;
            for pane in self.layout.iter_mut() {
                pane.base_view.scroll_step_px = step_px;
            }
        }
        if out.ensure_crop_text
            && let Some(buffer_id) = self.active_pane().buffer_id
        {
            let page = self.active_pane().active_page;
            self.ensure_page_text(buffer_id, page);
        }
        if out.persist_pane {
            self.persist_pane_doc_state(self.active_slot);
        }
        if out.ensure_visible_images {
            self.ensure_visible_page_images(self.active_slot);
        }
        if out.schedule_active {
            self.schedule_renders_for_slot(self.active_slot);
        }
        if out.schedule_all_and_stage {
            self.schedule_all_pane_renders();
            self.stage_visible_gpu_tiles(false);
        }
        if out.sync_epub_font {
            self.apply_epub_font_setting();
        } else if out.reflow_epubs {
            self.reflow_open_epubs();
        }
        // View changes can move the largest visible page.
        self.refresh_active_page(self.active_slot);
    }

    pub(super) fn execute_sys_pipe(&mut self, args: &[String]) {
        if args.is_empty() {
            self.toast_warn("Usage: :pipe [--region] <name>", "No pipe name supplied");
            return;
        }
        let (is_region, name) = if args[0] == "--region" {
            let Some(n) = args.get(1) else {
                self.enter_region_select(None);
                return;
            };
            (true, n.clone())
        } else {
            (
                self.resolve_pipe_config(&args[0]).is_some_and(|p| p.region),
                args[0].clone(),
            )
        };
        if self.resolve_pipe_config(&name).is_none() {
            tracing::warn!(pipe = %name, "unknown sys.pipe requested");
            self.toast_error(
                "Unknown pipe",
                format!("No [pipes.{name}] configured in config.toml"),
            );
            return;
        }
        if is_region {
            self.enter_region_select(Some(name));
        } else {
            self.launch_pipe(&name, None);
        }
    }

    pub(super) fn resolve_pipe_config(&self, name: &str) -> Option<crate::config::PipeConfig> {
        self.config
            .raw
            .pipes
            .get(name)
            .cloned()
            .or_else(|| (name == "ocr").then(crate::pipe::default_tesseract_ocr_pipe))
    }

    pub(super) fn launch_pipe(&mut self, name: &str, temp_crop: Option<PathBuf>) {
        if self.ipc_block_unsafe {
            tracing::warn!(pipe = %name, "blocked unsafe pipe launch over IPC");
            self.toast_warn(
                "Blocked over IPC",
                format!("pipe '{name}' requires --ipc-allow-unsafe"),
            );
            return;
        }
        let output_override = self.pipe.region_output_override.take();
        let Some(mut cfg) = self.resolve_pipe_config(name) else {
            tracing::warn!(pipe = %name, "launch_pipe called for unknown pipe");
            return;
        };
        if let Some(ov) = output_override {
            cfg.output = Some(ov);
        }
        let (source_page, file_str, buffer_id) = {
            let pane = self.active_pane();
            let Some(buffer_id) = pane.buffer_id else {
                tracing::warn!(pipe = %name, "sys.pipe aborted: no open buffer");
                self.toast_warn("No open buffer", "Open a document before running sys.pipe");
                return;
            };
            let file_s = self
                .buffers
                .get(buffer_id)
                .map(|b| b.path.to_string_lossy().into_owned())
                .unwrap_or_default();
            (pane.active_page, file_s, buffer_id)
        };
        let sel_text = self.active_selection().map(|s| s.text).unwrap_or_default();
        let page_text = self
            .ensure_page_text(buffer_id, source_page)
            .map(|t| crate::text::normalize_selected_text(&t.chars))
            .unwrap_or_default();
        let tokens = PipeTokens {
            selection: sel_text,
            page_text,
            region_png: temp_crop
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            file: file_str,
            page_1based: (source_page + 1).to_string(),
        };
        self.pipe.seq += 1;
        let seq = self.pipe.seq;
        self.pipe.active = Some((name.to_owned(), seq));
        tracing::info!(pipe = %name, seq, page = source_page + 1, has_region_crop = temp_crop.is_some(), sel_len = tokens.selection.len(), "launching sys.pipe");
        spawn_pipe_command(
            seq,
            name.to_owned(),
            cfg,
            tokens,
            source_page,
            temp_crop,
            self.worker_events_tx.clone(),
        );
    }
}
