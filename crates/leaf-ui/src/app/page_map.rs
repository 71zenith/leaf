use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, mouse_area, row, shader, text};
use iced::{Element, Length, Padding, Rectangle};

use leaf_core::buffer::Buffer;
use leaf_core::engine::page_map::{
    PAGE_MAP_CELL_H, PAGE_MAP_CELL_W, PAGE_MAP_GAP, PAGE_MAP_HEADER_H, PAGE_MAP_PAD,
    PAGE_MAP_ZOOM_BUCKET, PageMapState,
};
use leaf_core::pane::Pane;
use leaf_core::render::TileId;

use crate::theme::{SPACING_SM, SPACING_XS, UiTheme, to_iced_color};
use crate::viewport::{DrawPageQuad, DrawSolidRect, ViewportProgram};
use crate::widgets::{sharp_card_style, solid_fill, surface_header};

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
        let cols = PageMapState::cols_for_width(pw);
        let vis_rows = PageMapState::visible_rows(ph);

        let void_bg = to_iced_color(palette.base00);
        let card_bg = to_iced_color(palette.base01);
        let sel_border = to_iced_color(palette.base0d);
        let cur_border = to_iced_color(palette.base0b);
        let def_border = to_iced_color(palette.base03);
        let primary_fg = to_iced_color(palette.base05);
        let emphasis_fg = to_iced_color(palette.base06);
        let accent_fg = to_iced_color(palette.base0d);
        let shader_mode = pane.effective_view().shader;

        let header = surface_header(
            ui,
            &format!(
                "PAGE MAP · p.{}/{}",
                map.selected_page + 1,
                buffer.page_count()
            ),
            Some("hjkl move  enter jump  esc close"),
            PAGE_MAP_HEADER_H,
            PAGE_MAP_PAD,
            Some(card_bg),
            (pw - PAGE_MAP_PAD * 2.0).max(40.0),
        );

        let header_div = crate::widgets::hairline_h(def_border, hairline);

        let start_row = map.scroll_row;
        let total_rows = buffer.page_count().div_ceil(cols.max(1));
        let end_row = (start_row + vis_rows).min(total_rows);
        let label_h = (ui.sizes.caption * 1.6).ceil().max(18.0);
        let thumb_w = (PAGE_MAP_CELL_W - hairline * 2.0).max(20.0);
        let thumb_h = (PAGE_MAP_CELL_H - label_h - hairline * 3.0).max(20.0);

        let mut grid = column![].spacing(PAGE_MAP_GAP).width(Length::Fill);
        for row_idx in start_row..end_row {
            let mut r = row![].spacing(PAGE_MAP_GAP);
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
                let mut program = ViewportProgram::from_palette(
                    pane.id,
                    palette,
                    palette.base01,
                    self.gpu_sync.clone(),
                    self.modifiers,
                    Message::Viewport,
                );
                program.pages = vec![DrawPageQuad {
                    tile_id: cached_id,
                    rect: Rectangle {
                        x: 0.0,
                        y: 0.0,
                        width: thumb_w,
                        height: thumb_h,
                    },
                    uv_rect: [0.0, 0.0, 1.0, 1.0],
                    shader_mode,
                }];
                program.frame_rects = vec![DrawSolidRect {
                    rect: Rectangle {
                        x: 0.0,
                        y: 0.0,
                        width: thumb_w,
                        height: thumb_h,
                    },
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
                .height(Length::Fixed(label_h))
                .align_x(Horizontal::Center)
                .align_y(Vertical::Center)
                .style(move |_| solid_fill(footer_bg));

                let card = container(column![
                    thumb,
                    crate::widgets::hairline_h(border_color, hairline),
                    footer,
                ])
                .width(Length::Fixed(PAGE_MAP_CELL_W))
                .height(Length::Fixed(PAGE_MAP_CELL_H))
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

        let grid_row_w =
            cols as f32 * PAGE_MAP_CELL_W + cols.saturating_sub(1) as f32 * PAGE_MAP_GAP;
        let horiz_pad = (PAGE_MAP_PAD + ((pw - PAGE_MAP_PAD * 2.0 - grid_row_w).max(0.0) * 0.5))
            .floor()
            .max(SPACING_SM);

        let body = container(grid)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(Padding {
                top: PAGE_MAP_PAD,
                right: horiz_pad,
                bottom: SPACING_XS,
                left: horiz_pad,
            })
            .clip(true);

        container(
            column![header, header_div, body]
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| solid_fill(void_bg))
        ._boxed()
    }
}
