use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, mouse_area, row, shader, text};
use iced::{Element, Length, Rectangle};

use leaf_core::buffer::Buffer;
use leaf_core::engine::page_map::{PAGE_MAP_ZOOM_BUCKET, PageMapGrid, PageMapState};
use leaf_core::pane::Pane;
use leaf_core::render::TileId;

use crate::theme::{UiTheme, to_iced_color};
use crate::viewport::{DrawPageQuad, DrawSolidRect, ViewportProgram};
use crate::widgets::{sharp_card_style, solid_fill};

use super::{LeafApp, Message};

impl LeafApp {
    pub(super) fn view_page_map<'a>(
        &self,
        ui: &UiTheme,
        pane: &Pane,
        buffer: &Buffer,
        map: &PageMapState,
    ) -> Element<'a, Message> {
        let palette = &ui.palette;
        let hairline = ui.hairline();
        let font = ui.font();
        let bold_font = ui.bold_font();
        let (pw, ph) = pane.last_viewport;
        let pm_cfg = &self.engine.config().raw.page_map;
        let grid_metrics = PageMapGrid::compute_with_config(pw, ph, pm_cfg);
        let cols = grid_metrics.cols;
        let vis_rows = grid_metrics.rows;
        let cell_w = grid_metrics.cell_w;
        let cell_h = grid_metrics.cell_h;

        let void_bg = to_iced_color(palette.base00);
        let card_bg = to_iced_color(palette.base01);
        let sel_border = to_iced_color(palette.base0d);
        let cur_border = to_iced_color(palette.base0b);
        let def_border = to_iced_color(palette.base03);
        let primary_fg = to_iced_color(palette.base05);
        let emphasis_fg = to_iced_color(palette.base06);
        let accent_fg = to_iced_color(palette.base0d);
        let view = pane.effective_view();
        let shader_mode = view.shader;

        let total_rows = buffer.page_count().div_ceil(cols.max(1));
        let max_scroll = total_rows.saturating_sub(vis_rows);
        let start_row = map.scroll_row.min(max_scroll);
        let end_row = (start_row + vis_rows).min(total_rows);
        let label_h = (ui.sizes.caption * 1.6).ceil().max(18.0);
        let thumb_w = (cell_w - hairline * 2.0).max(20.0);
        let thumb_h = (cell_h - label_h - hairline * 3.0).max(20.0);

        let mut grid = column![].spacing(pm_cfg.gap).width(Length::Fill);
        for row_idx in start_row..end_row {
            let mut r = row![].spacing(pm_cfg.gap);
            for col_idx in 0..cols {
                let page_idx = (row_idx * cols + col_idx) as u32;
                if page_idx >= buffer.page_count() as u32 {
                    break;
                }
                let is_selected = page_idx == map.selected_page;
                let is_current = page_idx == pane.active_page;
                let border_color = if is_selected {
                    sel_border
                } else if is_current {
                    cur_border
                } else {
                    def_border
                };
                let label_color = if is_selected {
                    accent_fg
                } else if is_current {
                    emphasis_fg
                } else {
                    primary_fg
                };
                let req_id = TileId {
                    buffer_id: map.buffer_id,
                    reload_epoch: buffer.reload_epoch,
                    page_idx,
                    zoom_bucket: PAGE_MAP_ZOOM_BUCKET,
                };
                let cached_id = self.engine.best_available_tile_id(&req_id);
                if cached_id.is_none() {
                    tracing::trace!(
                        buffer_id = ?map.buffer_id,
                        page = page_idx,
                        epoch = ?buffer.reload_epoch,
                        zoom_bucket = PAGE_MAP_ZOOM_BUCKET,
                        "page map thumbnail tile miss"
                    );
                }
                let mut program = ViewportProgram::from_palette(
                    pane.id,
                    palette,
                    palette.base01,
                    self.gpu_sync.clone(),
                    self.modifiers,
                    Message::Viewport,
                );
                // Fit page inside (thumb_w, thumb_h) preserving its true aspect ratio.
                let page_sz = buffer.page_sizes[page_idx as usize];
                let page_aspect = (page_sz.width / page_sz.height.max(1.0)).clamp(0.25, 4.0);
                let cell_aspect = (thumb_w / thumb_h.max(1.0)).max(0.01);
                let (draw_w, draw_h) = if page_aspect > cell_aspect {
                    (thumb_w, (thumb_w / page_aspect).max(1.0))
                } else {
                    ((thumb_h * page_aspect).max(1.0), thumb_h)
                };
                let thumb_rect = Rectangle {
                    x: ((thumb_w - draw_w) * 0.5).floor().max(0.0),
                    y: ((thumb_h - draw_h) * 0.5).floor().max(0.0),
                    width: draw_w,
                    height: draw_h,
                };
                let mut pages = vec![DrawPageQuad {
                    tile_id: cached_id,
                    rect: thumb_rect,
                    uv_rect: [0.0, 0.0, 1.0, 1.0],
                    shader_mode,
                }];
                let page_key = buffer.page_key(page_idx);
                pages.extend(self.preserved_image_quads(
                    cached_id,
                    buffer.format,
                    &page_key,
                    &view,
                    [0.0, 0.0, 1.0, 1.0],
                    thumb_rect,
                ));
                program.pages = pages;
                program.frame_rects = vec![DrawSolidRect {
                    rect: thumb_rect,
                    color: palette.page_frame.to_array(),
                    border_color: None,
                }];
                let thumb = container(
                    shader(program)
                        .width(Length::Fixed(thumb_w))
                        .height(Length::Fixed(thumb_h)),
                )
                .width(Length::Fill)
                .height(Length::Fixed(thumb_h));

                let footer_bg = if is_selected {
                    ui.selection_bg()
                } else {
                    card_bg
                };
                let footer = container(
                    text(format!("{}", page_idx + 1))
                        .font(if is_selected { bold_font } else { font })
                        .size(ui.sizes.caption)
                        .color(label_color)
                        .wrapping(text::Wrapping::None),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Horizontal::Center)
                .align_y(Vertical::Center)
                .style(move |_| solid_fill(footer_bg));

                let card = container(column![
                    thumb,
                    crate::widgets::hairline_h(border_color, hairline),
                    footer,
                ])
                .width(Length::Fixed(cell_w))
                .height(Length::Fixed(cell_h))
                .padding(hairline)
                .clip(true)
                .style(move |_| sharp_card_style(card_bg, border_color, hairline));

                r = r.push(
                    mouse_area(card)
                        .on_press(Message::PageMapJump(page_idx))
                        ._boxed(),
                );
            }
            grid = grid.push(r._boxed());
        }

        let body = container(grid)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(pm_cfg.padding)
            .clip(true);

        container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| solid_fill(void_bg))
            ._boxed()
    }
}
