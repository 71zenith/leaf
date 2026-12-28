use super::*;
use crate::highlights::NewHighlight;

pub(super) struct ActiveSelection {
    pub(super) buffer_id: BufferId,
    pub(super) page: u32,
    pub(super) text: String,
    pub(super) rects: Vec<[f32; 4]>,
    pub(super) extra_page_rects: Vec<(u32, Vec<[f32; 4]>)>,
}

impl AppState {
    /// Extract non-empty text and page rects from the active visual or mouse
    /// selection so highlights, TTS, and lookups share one seam.
    pub(super) fn active_selection(&mut self) -> Option<ActiveSelection> {
        if let Some((first, last)) = self.visual_bounds()
            && let Some(v) = &self.sel_vis.visual
        {
            let buffer_id = v.buffer_id;
            let linewise = v.kind == crate::pane::visual::VisualKind::Line;
            let text = self.visual_range_text(first, last, linewise);
            if text.trim().is_empty() {
                return None;
            }
            let rects = self.visual_rects_for_page(buffer_id, first.page);
            let mut extra_page_rects = Vec::new();
            for p in (first.page + 1)..=last.page {
                let pr = self.visual_rects_for_page(buffer_id, p);
                if !pr.is_empty() {
                    extra_page_rects.push((p, pr));
                }
            }
            Some(ActiveSelection {
                buffer_id,
                page: first.page,
                text,
                rects,
                extra_page_rects,
            })
        } else if let Some(sel) = self.sel_vis.selection.clone() {
            let buffer_id = sel.version.buffer_id;
            let ((page, _), (last_page, _)) = sel.ordered();
            let text = self
                .selection_yank_text(&sel)
                .filter(|t| !t.trim().is_empty())?;
            let rects = self
                .buffers
                .get(buffer_id)
                .map(|b| self.selection_line_rects(&b.page_key(page)))
                .unwrap_or_default();
            let mut extra_page_rects = Vec::new();
            if let Some(b) = self.buffers.get(buffer_id) {
                let keys: Vec<_> = ((page + 1)..=last_page)
                    .map(|p| (p, b.page_key(p)))
                    .collect();
                for (p, key) in keys {
                    let pr = self.selection_line_rects(&key);
                    if !pr.is_empty() {
                        extra_page_rects.push((p, pr));
                    }
                }
            }
            Some(ActiveSelection {
                buffer_id,
                page,
                text,
                rects,
                extra_page_rects,
            })
        } else {
            None
        }
    }

    /// Save the active selection as a persistent highlight (optional note,
    /// `[view] highlight_color`).
    pub fn highlight_add(&mut self, note: String) {
        let default_color = self.config.raw.view.highlight_color;
        self.highlight_add_colored(default_color, note);
    }

    /// Set or cycle the color of the last highlight on the active page.
    pub fn highlight_set_color(&mut self, raw_color: Option<&str>) {
        let explicit = match raw_color.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => match crate::highlights::HighlightColor::parse(raw) {
                Some(c) => Some(c),
                None => {
                    self.toast_warn(
                        "Invalid highlight color",
                        "Expected yellow|green|blue|red|purple",
                    );
                    return;
                }
            },
            None => None,
        };
        let Some(buffer_id) = self.active_pane().buffer_id else {
            self.toast_warn("No document", "Open a document first");
            return;
        };
        let page = self.active_pane().active_page;
        let Some(doc_path) = self.buffers.get(buffer_id).map(|b| b.path.clone()) else {
            return;
        };
        if let Some(updated) = self
            .user
            .highlights
            .set_color_last_on_page(&doc_path, page, explicit)
        {
            if let Some(store) = &self.store {
                store.upsert_highlight(updated.clone());
            }
            self.toast_ok(
                format!("Highlight color: {}", updated.color.label()),
                format!("p.{} (#{})", page + 1, updated.id),
            );
        } else {
            self.toast_warn("No highlights", "No highlights on this page");
        }
    }

    pub fn highlight_add_colored(
        &mut self,
        color: crate::highlights::HighlightColor,
        note: String,
    ) {
        let Some(ActiveSelection {
            buffer_id,
            page,
            text,
            rects,
            extra_page_rects,
        }) = self.active_selection()
        else {
            self.toast_warn("No selection", "Select text first to highlight it");
            return;
        };
        let Some(doc_path) = self.buffers.get(buffer_id).map(|b| b.path.clone()) else {
            return;
        };
        let now_unix = self.clock.unix_secs();
        let entry = self.user.highlights.add_with_color(
            NewHighlight {
                doc_path: doc_path.clone(),
                page,
                rects,
                text,
                note,
                color,
            },
            now_unix,
        );
        tracing::info!(
            id = entry.id,
            page = page + 1,
            color = color.label(),
            "highlight added"
        );
        if let Some(store) = &self.store {
            store.upsert_highlight(entry);
        }
        for (extra_page, extra_rects) in extra_page_rects {
            let cont = self.user.highlights.add_with_color(
                NewHighlight {
                    doc_path: doc_path.clone(),
                    page: extra_page,
                    rects: extra_rects,
                    text: String::new(),
                    note: String::new(),
                    color,
                },
                now_unix,
            );
            if let Some(store) = &self.store {
                store.upsert_highlight(cont);
            }
        }
        self.exit_visual();
        self.sel_vis.selection = None;
        self.refresh_selection_or_search_flag();
        self.toast_ok(
            format!("Highlighted ({})", color.label()),
            format!("p.{}", page + 1),
        );
    }

    pub fn highlight_rects_for_page(&self, buffer_id: BufferId, page: u32) -> Vec<[f32; 4]> {
        let Some(doc_path) = self.buffers.get(buffer_id).map(|b| &b.path) else {
            return Vec::new();
        };
        self.user.highlights.rects_for_page(doc_path, page)
    }

    pub fn colored_highlight_rects_for_page(
        &self,
        buffer_id: BufferId,
        page: u32,
    ) -> Vec<([f32; 4], crate::highlights::HighlightColor)> {
        let Some(doc_path) = self.buffers.get(buffer_id).map(|b| &b.path) else {
            return Vec::new();
        };
        self.user.highlights.colored_rects_for_page(doc_path, page)
    }

    pub fn highlight_delete(&mut self, id: u64) {
        if self.user.highlights.delete(id) {
            tracing::info!(id, "highlight deleted");
            if let Some(store) = &self.store {
                store.delete_highlight(id);
            }
            self.toast_info("Highlight deleted", format!("#{id}"));
        }
    }

    /// Remove a highlight by id, or the most recent one on the active page when
    /// no id is given.
    pub fn highlight_remove(&mut self, id_arg: Option<&str>) {
        if let Some(raw) = id_arg.map(str::trim).filter(|s| !s.is_empty()) {
            match raw.parse::<u64>() {
                Ok(id) => {
                    if self.user.highlights.delete(id) {
                        if let Some(store) = &self.store {
                            store.delete_highlight(id);
                        }
                        self.toast_info("Highlight removed", format!("#{id}"));
                    } else {
                        self.toast_warn("Highlight not found", format!("#{id}"));
                    }
                }
                Err(_) => {
                    self.toast_warn("Invalid highlight id", raw.to_owned());
                }
            }
            return;
        }
        let Some(buffer_id) = self.active_pane().buffer_id else {
            self.toast_warn("No document", "Open a document first");
            return;
        };
        let page = self.active_pane().active_page;
        let Some(doc_path) = self.buffers.get(buffer_id).map(|b| b.path.clone()) else {
            return;
        };
        if let Some(removed) = self.user.highlights.remove_last_on_page(&doc_path, page) {
            if let Some(store) = &self.store {
                store.delete_highlight(removed.id);
            }
            self.toast_info(
                "Highlight removed",
                format!("p.{} (#{})", page + 1, removed.id),
            );
        } else {
            self.toast_warn("No highlights", "No highlights on this page");
        }
    }

    pub fn highlight_export_markdown(&mut self) {
        self.highlight_export_markdown_filtered(None);
    }

    pub fn highlight_export_markdown_filtered(&mut self, color_arg: Option<&str>) {
        let color_filter = match color_arg.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => match crate::highlights::HighlightColor::parse(raw) {
                Some(c) => Some(c),
                None => {
                    self.toast_warn(
                        "Invalid highlight color",
                        "Expected yellow|green|blue|red|purple",
                    );
                    return;
                }
            },
            None => None,
        };
        let Some(buffer_id) = self.active_pane().buffer_id else {
            self.toast_warn("No document", "Open a document first");
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return;
        };
        let items = self
            .user
            .highlights
            .for_doc_color(&buffer.path, color_filter);
        if items.is_empty() {
            self.toast_warn(
                "No highlights",
                match color_filter {
                    Some(c) => format!("No {} highlights in this document", c.label()),
                    None => "Highlight text first before exporting".to_owned(),
                },
            );
            return;
        }
        let title = if buffer.title.trim().is_empty() {
            buffer
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Highlights".to_owned())
        } else {
            buffer.title.clone()
        };
        let md = self
            .user
            .highlights
            .export_markdown_filtered(&buffer.path, &title, color_filter);
        tracing::info!(count = items.len(), filter = ?color_filter, "exported highlights as markdown");
        self.pending_effects.push(EngineEffect::CopyToClipboard(md));
        self.toast_ok(
            "Exported highlights",
            format!("{} copied as Markdown", items.len()),
        );
    }

    fn visual_rects_for_page(&self, buffer_id: BufferId, page: u32) -> Vec<[f32; 4]> {
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return Vec::new();
        };
        let page_key = buffer.page_key(page);
        let Some(text) = self.caches.text_cache.peek(&page_key) else {
            return Vec::new();
        };
        let Some((first, last)) = self.visual_bounds() else {
            return Vec::new();
        };
        let (mut from, mut to) = if page == first.page && page == last.page {
            (first.idx, last.idx)
        } else if page == first.page {
            (first.idx, text.chars.len().saturating_sub(1))
        } else if page == last.page {
            (0, last.idx)
        } else {
            (0, text.chars.len().saturating_sub(1))
        };
        if self
            .sel_vis
            .visual
            .as_ref()
            .is_some_and(|v| v.kind == crate::pane::visual::VisualKind::Line)
        {
            from = crate::pane::visual::visual_range(
                text,
                crate::pane::visual::VisualKind::Line,
                from,
                from,
            )
            .0;
            to = crate::pane::visual::visual_range(
                text,
                crate::pane::visual::VisualKind::Line,
                to,
                to,
            )
            .1;
        }
        if from > to || to >= text.chars.len() {
            return Vec::new();
        }
        crate::text::merge_line_union_rects(text.chars[from..=to].iter())
    }
}
