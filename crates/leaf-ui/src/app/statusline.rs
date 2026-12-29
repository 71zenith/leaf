use iced::Element;

use leaf_core::buffer::Buffer;
use leaf_core::pane::{Pane, ScrollMode, SpreadMode, compute_layout_with_metrics};

use crate::theme::UiTheme;
use crate::widgets::statusline::{StatuslineData, statusline};

use super::{LeafApp, Message};

impl LeafApp {
    pub(super) fn view_statusline<'a>(
        &'a self,
        ui: &UiTheme,
        pane: &Pane,
        buffer: Option<&'a Buffer>,
    ) -> Element<'a, Message> {
        let view = pane.effective_view();
        let mut data = StatuslineData {
            mode_label: self.engine.status_mode_label(),
            search_counter: None,
            filter_label: None,
            selection_active: false,
            pipe_label: self.engine.status_pipe_label(),
            format_label: None,
            scroll_flags: Vec::new(),
            shader_label: None,
            eta_label: None,
            tts_label: self.engine.tts_status_label(),
            hovered_link: None,
            pending_keys: self.engine.input_router().resolver.pending_display(),
            zoom_label: String::new(),
            physical_page_label: String::new(),
            logical_page_label: None,
        };

        if let Some(buffer) = buffer {
            let (viewport_width, viewport_height) = pane.last_viewport;
            let layout = compute_layout_with_metrics(
                buffer,
                &view,
                pane.anchor,
                pane.just_jumped,
                viewport_width,
                viewport_height,
                self.engine.layout_metrics(),
            );
            let active_row = layout
                .rows
                .iter()
                .find(|row| {
                    row.pages
                        .iter()
                        .any(|page| page.page_idx == pane.active_page)
                })
                .or_else(|| layout.rows.get(layout.active_row));
            data.physical_page_label = if let Some(row) = active_row {
                let first = row
                    .pages
                    .iter()
                    .map(|page| page.page_idx + 1)
                    .min()
                    .unwrap_or(pane.active_page + 1);
                let last = row
                    .pages
                    .iter()
                    .map(|page| page.page_idx + 1)
                    .max()
                    .unwrap_or(first);
                if first == last {
                    format!("{first}/{}", buffer.page_count())
                } else {
                    format!("{first}-{last}/{}", buffer.page_count())
                }
            } else {
                format!("{}/{}", pane.active_page + 1, buffer.page_count())
            };
            data.logical_page_label = buffer
                .page_label(pane.active_page as usize)
                .map(|label| format!("({label})"));

            let mut scroll_flags = vec![match view.scroll_mode {
                ScrollMode::Continuous => "CONT",
                ScrollMode::Paged => "PAGE",
            }];
            if view.spread == SpreadMode::Dual {
                scroll_flags.push("DUAL");
            }
            if view.direction == leaf_core::pane::ReadingDirection::Rtl {
                scroll_flags.push("RTL");
            }
            if self.engine.crop_margins_for_pane(pane) {
                scroll_flags.push("CROP");
            }
            if self.engine.sync_scroll() && self.engine.layout().is_dual() {
                scroll_flags.push("SYNC");
            }
            if self.engine.is_auto_scrolling() {
                scroll_flags.push("AUTO");
            }

            data.search_counter = (self.engine.search().buffer_id == Some(buffer.id))
                .then(|| self.engine.search().status_badge())
                .flatten();
            data.selection_active = self
                .engine
                .selection()
                .as_ref()
                .is_some_and(|selection| Some(selection.version.buffer_id) == pane.buffer_id);
            data.format_label = Some(buffer.format.as_str());
            data.scroll_flags = scroll_flags;
            data.shader_label = view.shader.label();
            let display_scale = if self.engine.crop_margins_for_pane(pane) {
                let key = leaf_core::buffer::PageKey::new(buffer.version(), pane.active_page);
                layout.scale * self.engine.page_crop_scale_for_pane(pane, &key)
            } else {
                layout.scale
            };
            data.zoom_label = view.zoom_mode.format_status(display_scale);
            if let Some(map) = self.engine.page_map().filter(|m| m.pane_id == pane.id) {
                data.physical_page_label =
                    format!("{}/{}", map.selected_page + 1, buffer.page_count());
                data.logical_page_label = buffer
                    .page_label(map.selected_page as usize)
                    .map(|label| format!("({label})"));
            } else {
                data.hovered_link = self
                    .engine
                    .hovered_link()
                    .as_ref()
                    .filter(|(pane_id, _)| *pane_id == pane.id)
                    .map(|(_, link)| match &link.target {
                        leaf_core::buffer::LinkTarget::External(url) => url.clone(),
                        leaf_core::buffer::LinkTarget::Internal { page_idx, .. } => {
                            format!("-> p.{}", page_idx + 1)
                        }
                    });
            }
            data.eta_label = self
                .engine
                .statusline_session_and_eta(buffer, pane.active_page);
        } else if let Some(library) = pane.library() {
            if !library.filter_query.is_empty() {
                data.filter_label = library.status_filter_badge();
            }
            let view_label = match library.view_mode {
                leaf_core::config::LibraryViewMode::Grid => "GRID",
                leaf_core::config::LibraryViewMode::List => "LIST",
            };
            data.scroll_flags = vec![view_label];
            let visible = library.total_visible_items();
            let total = library.all_items.len();
            data.physical_page_label = if !library.filter_query.is_empty() && visible != total {
                format!("{visible} / {total} books")
            } else {
                format!("{visible} books")
            };
        }

        statusline(
            ui,
            &data,
            self.window_size.width,
            Message::StatuslineModeClick,
            Message::StatuslineZoomClick,
            Message::StatuslineTtsClick,
            Message::StatuslineSessionClick,
        )
    }
}
