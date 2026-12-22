use super::*;

impl AppState {
    /// Save the active visual or mouse selection as a persistent highlight
    /// (with an optional short note).
    pub fn highlight_add(&mut self, note: String) {
        let extracted: Option<(BufferId, u32, Vec<[f32; 4]>, String)> = if let Some((first, last)) =
            self.visual_bounds()
            && let Some(v) = &self.visual
        {
            let bid = v.buffer_id;
            let linewise = v.kind == crate::pane::visual::VisualKind::Line;
            let txt = self.visual_range_text(first, last, linewise);
            let rects = self.visual_rects_for_page(bid, first.page);
            (!txt.trim().is_empty()).then_some((bid, first.page, rects, txt))
        } else if let Some(sel) = self.selection.clone() {
            let bid = sel.version.buffer_id;
            let page = sel.ordered().0.0;
            let rects = self
                .buffers
                .get(bid)
                .map(|b| self.selection_line_rects(&b.page_key(page)))
                .unwrap_or_default();
            self.selection_yank_text(&sel)
                .filter(|t| !t.trim().is_empty())
                .map(|txt| (bid, page, rects, txt))
        } else {
            None
        };

        let Some((buffer_id, page, rects, text)) = extracted else {
            self.push_toast(
                NotifySeverity::Warn,
                "No selection",
                "Select text first to highlight it",
            );
            return;
        };
        let Some(doc_path) = self.buffers.get(buffer_id).map(|b| b.path.clone()) else {
            return;
        };
        let now_unix = self.clock.unix_secs();
        self.highlights
            .add(doc_path, page, rects, text, note, now_unix);
        self.push_toast(NotifySeverity::Ok, "Highlighted", format!("p.{}", page + 1));
    }

    pub fn highlight_rects_for_page(&self, buffer_id: BufferId, page: u32) -> Vec<[f32; 4]> {
        let Some(doc_path) = self.buffers.get(buffer_id).map(|b| &b.path) else {
            return Vec::new();
        };
        self.highlights.rects_for_page(doc_path, page)
    }

    pub fn highlight_delete(&mut self, id: u64) {
        if self.highlights.delete(id) {
            self.push_toast(NotifySeverity::Info, "Highlight deleted", format!("#{id}"));
        }
    }

    /// Remove a highlight by numeric id, or the most recent highlight on the
    /// active pane's current page when no id is supplied.
    pub fn highlight_remove(&mut self, id_arg: Option<&str>) {
        if let Some(raw) = id_arg.map(str::trim).filter(|s| !s.is_empty()) {
            match raw.parse::<u64>() {
                Ok(id) => {
                    if self.highlights.delete(id) {
                        self.push_toast(
                            NotifySeverity::Info,
                            "Highlight removed",
                            format!("#{id}"),
                        );
                    } else {
                        self.push_toast(
                            NotifySeverity::Warn,
                            "Highlight not found",
                            format!("#{id}"),
                        );
                    }
                }
                Err(_) => {
                    self.push_toast(NotifySeverity::Warn, "Invalid highlight id", raw.to_owned());
                }
            }
            return;
        }
        let Some(buffer_id) = self.active_pane().buffer_id else {
            self.push_toast(NotifySeverity::Warn, "No document", "Open a document first");
            return;
        };
        let page = self.active_pane().active_page;
        let Some(doc_path) = self.buffers.get(buffer_id).map(|b| b.path.clone()) else {
            return;
        };
        if let Some(removed) = self.highlights.remove_last_on_page(&doc_path, page) {
            self.push_toast(
                NotifySeverity::Info,
                "Highlight removed",
                format!("p.{} (#{})", page + 1, removed.id),
            );
        } else {
            self.push_toast(
                NotifySeverity::Warn,
                "No highlights",
                "No highlights on this page",
            );
        }
    }

    pub fn highlight_export_markdown(&mut self) {
        let Some(buffer_id) = self.active_pane().buffer_id else {
            self.push_toast(NotifySeverity::Warn, "No document", "Open a document first");
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return;
        };
        let items = self.highlights.for_doc(&buffer.path);
        if items.is_empty() {
            self.push_toast(
                NotifySeverity::Warn,
                "No highlights",
                "Highlight text first before exporting",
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
        let md = self.highlights.export_markdown(&buffer.path, &title);
        self.pending_effects.push(EngineEffect::CopyToClipboard(md));
        self.push_toast(
            NotifySeverity::Ok,
            "Exported highlights",
            format!("{} copied as Markdown", items.len()),
        );
    }

    fn visual_rects_for_page(&self, buffer_id: BufferId, page: u32) -> Vec<[f32; 4]> {
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return Vec::new();
        };
        let page_key = buffer.page_key(page);
        let Some(text) = self.text_cache.peek(&page_key) else {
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
