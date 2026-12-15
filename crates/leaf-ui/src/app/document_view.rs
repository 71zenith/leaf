use std::sync::Arc;

use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{container, row, shader, text};
use iced::{Element, Length, Padding, Rectangle};

use leaf_core::InputMode;
use leaf_core::buffer::Buffer;
use leaf_core::pane::{ComputedLayout, Pane, effective_display_scroll, quantize_zoom_bucket};

use crate::theme::{UiTheme, to_iced_color};
use crate::viewport::{DrawPageQuad, DrawSolidRect, ViewportProgram};
use crate::widgets::sharp_card_style;

use super::{LeafApp, Message};

impl LeafApp {
    pub(super) fn view_link_hint_badges<'a>(
        &self,
        ui: &UiTheme,
        pane: &Pane,
        layout: &ComputedLayout,
        hints: &leaf_core::keymap::LinkHintState,
    ) -> Vec<Element<'a, Message>> {
        let (viewport_w, viewport_h) = pane.last_viewport;
        let (display_scroll_x, display_scroll_y) =
            effective_display_scroll(pane, layout, viewport_w, viewport_h);
        let palette = &ui.palette;
        let font = ui.font();
        let bold_font = ui.bold_font();
        let size = ui.sizes.statusline;
        let hairline = ui.hairline();
        let bg = to_iced_color(palette.base01);
        let border_col = to_iced_color(palette.base0a);
        let typed_color = to_iced_color(palette.base04);
        let remaining_color = to_iced_color(palette.base0a);
        let badge_h = (size * 1.55).round().max(18.0);
        let char_advance = ui.char_advance(size);

        let mut layers = Vec::new();
        for item in hints.matching_items() {
            // Find page geometry in current layout so hints stay pinned during smooth scroll.
            let Some(page_pos) = layout
                .rows
                .iter()
                .flat_map(|r| r.pages.iter())
                .find(|page| page.page_idx == item.link.source_page)
            else {
                continue;
            };
            let px = page_pos.doc_x - display_scroll_x;
            let py = page_pos.doc_y - display_scroll_y;
            let link_x = px + item.link.rect_norm[0] * page_pos.width_px;
            let link_y = py + item.link.rect_norm[1] * page_pos.height_px;
            let badge_w = (item.label.len() as f32 * char_advance + 10.0).ceil();
            let clamped_x = link_x.clamp(4.0, (viewport_w - badge_w - 4.0).max(4.0));
            let clamped_y = link_y.clamp(4.0, (viewport_h - badge_h - 4.0).max(4.0));

            let typed_len = hints.typed.len().min(item.label.len());
            let (typed_part, rem_part) = item.label.split_at(typed_len);
            let mut label_row = row![].align_y(Vertical::Center);
            if !typed_part.is_empty() {
                label_row = label_row.push(
                    text(typed_part.to_owned())
                        .font(font)
                        .size(size)
                        .color(typed_color)
                        .wrapping(text::Wrapping::None),
                );
            }
            label_row = label_row.push(
                text(rem_part.to_owned())
                    .font(bold_font)
                    .size(size)
                    .color(remaining_color)
                    .wrapping(text::Wrapping::None),
            );

            let badge = container(label_row)
                .height(Length::Fixed(badge_h))
                .padding([0.0, 5.0])
                .align_y(Vertical::Center)
                .style(move |_| sharp_card_style(bg, border_col, hairline));

            layers.push(
                container(badge)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(Padding {
                        top: clamped_y,
                        right: 0.0,
                        bottom: 0.0,
                        left: clamped_x,
                    })
                    .align_x(Horizontal::Left)
                    .align_y(Vertical::Top)
                    ._boxed(),
            );
        }
        layers
    }

    pub(super) fn view_document_shader(
        &self,
        ui: &UiTheme,
        pane: &Pane,
        buf: &Buffer,
        layout: &ComputedLayout,
        is_focused: bool,
    ) -> Element<'_, Message> {
        let view = pane.effective_view();
        let (viewport_w, viewport_h) = pane.last_viewport;
        let (display_scroll_x, display_scroll_y) =
            effective_display_scroll(pane, layout, viewport_w, viewport_h);

        let bucket = quantize_zoom_bucket(layout.scale, self.engine.scale_factor());
        let epoch = buf.reload_epoch;
        let frame_rgba = ui.palette.page_frame.to_array();
        let is_dark = view.shader == leaf_core::pane::ShaderMode::Dark;
        let sel_rgb = ui.palette.base0d;
        let active_hit_rgb = ui.palette.base0a;
        let show_search_for_pane = self.engine.active_pane().buffer_id == Some(buf.id);

        let mut pages = Vec::new();
        let mut frame_rects = Vec::new();
        let mut overlay_rects = Vec::new();

        for row in &layout.rows {
            let sy_top = row.doc_y - display_scroll_y;
            let sy_bot = sy_top + row.height_px;
            if sy_bot < -20.0 || sy_top > viewport_h + 20.0 {
                continue;
            }

            frame_rects.push(DrawSolidRect {
                rect: Rectangle {
                    x: row.doc_x - display_scroll_x,
                    y: sy_top,
                    width: row.width_px,
                    height: row.height_px,
                },
                color: frame_rgba,
                border_color: None,
            });

            for p in &row.pages {
                let tile_id = self
                    .engine
                    .tiles()
                    .best_available_with_epoch_fallback_cached(buf.id, epoch, p.page_idx, bucket);
                let page_x = p.doc_x - display_scroll_x;
                let page_y = p.doc_y - display_scroll_y;
                pages.push(DrawPageQuad {
                    tile_id,
                    rect: Rectangle {
                        x: page_x,
                        y: page_y,
                        width: p.width_px,
                        height: p.height_px,
                    },
                    uv_rect: [0.0, 0.0, 1.0, 1.0],
                    shader_mode: view.shader,
                });

                // Hovered link visual highlight (`base0D` tint + crisp 1px border).
                if is_focused
                    && let Some((hl_pid, hl_link)) = &self.engine.hovered_link()
                    && *hl_pid == pane.id
                    && hl_link.source_page == p.page_idx
                {
                    let r = hl_link.rect_norm;
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: page_y + r[1] * p.height_px,
                            width: ((r[2] - r[0]) * p.width_px).max(4.0),
                            height: ((r[3] - r[1]) * p.height_px).max(4.0),
                        },
                        color: [sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.20],
                        border_color: Some([sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.88]),
                    });
                }

                // Matching on-canvas link hint outlines (`base0A`).
                if is_focused
                    && self.engine.mode() == InputMode::LinkHints
                    && let Some(hints) = &self.engine.link_hints()
                    && hints.pane_id == pane.id
                {
                    for item in hints.matching_items() {
                        if item.link.source_page != p.page_idx {
                            continue;
                        }
                        let r = item.link.rect_norm;
                        overlay_rects.push(DrawSolidRect {
                            rect: Rectangle {
                                x: page_x + r[0] * p.width_px,
                                y: page_y + r[1] * p.height_px,
                                width: ((r[2] - r[0]) * p.width_px).max(4.0),
                                height: ((r[3] - r[1]) * p.height_px).max(4.0),
                            },
                            color: [active_hit_rgb.r, active_hit_rgb.g, active_hit_rgb.b, 0.14],
                            border_color: Some([
                                active_hit_rgb.r,
                                active_hit_rgb.g,
                                active_hit_rgb.b,
                                0.90,
                            ]),
                        });
                    }
                }

                for r in self.engine.selection_line_rects(&buf.page_key(p.page_idx)) {
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: page_y + r[1] * p.height_px,
                            width: (r[2] - r[0]) * p.width_px,
                            height: (r[3] - r[1]) * p.height_px,
                        },
                        color: [
                            sel_rgb.r,
                            sel_rgb.g,
                            sel_rgb.b,
                            if is_dark { 0.18 } else { 0.24 },
                        ],
                        border_color: if is_dark {
                            Some([sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.85])
                        } else {
                            None
                        },
                    });
                }

                {
                    let (vis_rects, vis_caret) = self.engine.visual_page_rects(buf.id, p.page_idx);
                    for r in vis_rects {
                        overlay_rects.push(DrawSolidRect {
                            rect: Rectangle {
                                x: page_x + r[0] * p.width_px,
                                y: page_y + r[1] * p.height_px,
                                width: (r[2] - r[0]) * p.width_px,
                                height: (r[3] - r[1]) * p.height_px,
                            },
                            color: [sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.32],
                            border_color: None,
                        });
                    }
                    if let Some(r) = vis_caret {
                        overlay_rects.push(DrawSolidRect {
                            rect: Rectangle {
                                x: page_x + r[0] * p.width_px,
                                y: page_y + r[1] * p.height_px,
                                width: (r[2] - r[0]) * p.width_px,
                                height: (r[3] - r[1]) * p.height_px,
                            },
                            color: [sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.0],
                            border_color: Some([sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.95]),
                        });
                    }
                }

                // Dictionary match underline (`2px` base0D).
                for r in self
                    .engine
                    .dict_underline_rects_for_page(pane.id, p.page_idx)
                {
                    let ul_h = 2.0_f32;
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: (page_y + r[3] * p.height_px - ul_h).max(page_y),
                            width: ((r[2] - r[0]) * p.width_px).max(2.0),
                            height: ul_h,
                        },
                        color: [sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.95],
                        border_color: None,
                    });
                }

                // Post-shader search hit overlays (`base0A` active / `base0D` passive).
                if show_search_for_pane && !self.engine.search().hits.is_empty() {
                    let start = self
                        .engine
                        .search()
                        .hits
                        .partition_point(|h| h.page_idx < p.page_idx);
                    for hit in &self.engine.search().hits[start..] {
                        if hit.page_idx != p.page_idx {
                            break;
                        }
                        let is_active_hit = self.engine.search().active_hit == Some(hit.hit_idx);
                        let c = if is_active_hit {
                            active_hit_rgb
                        } else {
                            sel_rgb
                        };
                        let alpha = if is_dark {
                            if is_active_hit { 0.22 } else { 0.14 }
                        } else if is_active_hit {
                            0.36
                        } else {
                            0.22
                        };
                        let border_color = if is_dark {
                            Some([c.r, c.g, c.b, if is_active_hit { 0.95 } else { 0.72 }])
                        } else if is_active_hit {
                            Some([c.r, c.g, c.b, 0.90])
                        } else {
                            None
                        };
                        for r in &hit.line_rects {
                            overlay_rects.push(DrawSolidRect {
                                rect: Rectangle {
                                    x: page_x + r[0] * p.width_px,
                                    y: page_y + r[1] * p.height_px,
                                    width: (r[2] - r[0]) * p.width_px,
                                    height: (r[3] - r[1]) * p.height_px,
                                },
                                color: [c.r, c.g, c.b, alpha],
                                border_color,
                            });
                        }
                    }
                }
            }
        }

        // `RegionSelect` dimmed canvas overlay + rubber-band rectangle.
        let is_region_select = is_focused && self.engine.mode() == InputMode::RegionSelect;
        if is_region_select {
            overlay_rects.push(DrawSolidRect {
                rect: Rectangle {
                    x: 0.0,
                    y: 0.0,
                    width: viewport_w,
                    height: viewport_h,
                },
                color: [0.0, 0.0, 0.0, 0.42],
                border_color: None,
            });
            if let Some(reg) = &self.engine.region_select_state()
                && reg.pane_id == pane.id
                && let Some([rx, ry, rw, rh]) = reg.normalized_pane_rect()
                && rw > 1.0
                && rh > 1.0
            {
                overlay_rects.push(DrawSolidRect {
                    rect: Rectangle {
                        x: rx,
                        y: ry,
                        width: rw,
                        height: rh,
                    },
                    color: [sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.14],
                    border_color: Some([sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.95]),
                });
            }
        }

        let over_link = is_focused
            && self
                .engine
                .hovered_link()
                .as_ref()
                .is_some_and(|(pid, _)| *pid == pane.id);

        let program = ViewportProgram {
            pane_id: pane.id,
            interactive: true,
            is_focused,
            over_link,
            is_region_select,
            void_color: ui.palette.base00,
            dark_paper: ui.palette.dark_paper,
            dark_ink: ui.palette.base05,
            sepia_paper: ui.palette.sepia_paper,
            sepia_ink: ui.palette.sepia_ink,
            wheel_scroll_px: self.engine.config().raw.view.wheel_scroll_px,
            wheel_zoom_step: self.engine.config().raw.view.wheel_zoom_step,
            pages,
            frame_rects,
            overlay_rects,
            gpu_sync: Arc::clone(&self.gpu_sync),
            modifiers: self.modifiers,
            on_interaction: Message::Viewport,
        };

        shader(program)
            .width(Length::Fill)
            .height(Length::Fill)
            ._boxed()
    }

    pub(super) fn view_magnify_lens(
        &self,
        ui: &UiTheme,
        pane: &Pane,
        buf: &Buffer,
        layout: &ComputedLayout,
        magnify: &leaf_core::pane::MagnifyState,
    ) -> Option<Element<'_, Message>> {
        let view = pane.effective_view();
        let (viewport_w, viewport_h) = pane.last_viewport;
        let (display_scroll_x, display_scroll_y) =
            effective_display_scroll(pane, layout, viewport_w, viewport_h);
        let [lens_x, lens_y, lens_w, lens_h] = magnify.lens_rect_in_pane(viewport_w, viewport_h);
        // Anchor on the lens box's clamped centre, not the raw reticle:
        // at pane edges the box is displaced inward.
        let (center_x, center_y) = (lens_x + lens_w * 0.5, lens_y + lens_h * 0.5);
        let target_page = layout.rows.iter().flat_map(|r| r.pages.iter()).find(|p| {
            let px = p.doc_x - display_scroll_x;
            let py = p.doc_y - display_scroll_y;
            center_x >= px
                && center_x <= px + p.width_px
                && center_y >= py
                && center_y <= py + p.height_px
        })?;

        let px = target_page.doc_x - display_scroll_x;
        let py = target_page.doc_y - display_scroll_y;
        let nx = ((center_x - px) / target_page.width_px.max(1.0)).clamp(0.0, 1.0);
        let ny = ((center_y - py) / target_page.height_px.max(1.0)).clamp(0.0, 1.0);

        let zoomed_w = target_page.width_px * magnify.zoom_factor;
        let zoomed_h = target_page.height_px * magnify.zoom_factor;
        let draw_x = lens_w * 0.5 - nx * zoomed_w;
        let draw_y = lens_h * 0.5 - ny * zoomed_h;

        let mag_bucket = quantize_zoom_bucket(
            layout.scale * magnify.zoom_factor,
            self.engine.scale_factor(),
        );
        let tile_id = self
            .engine
            .tiles()
            .best_available_with_epoch_fallback_cached(
                buf.id,
                buf.reload_epoch,
                target_page.page_idx,
                mag_bucket,
            );

        let program = ViewportProgram {
            pane_id: pane.id,
            interactive: false,
            is_focused: false,
            over_link: false,
            is_region_select: false,
            void_color: ui.palette.base00,
            dark_paper: ui.palette.dark_paper,
            dark_ink: ui.palette.base05,
            sepia_paper: ui.palette.sepia_paper,
            sepia_ink: ui.palette.sepia_ink,
            wheel_scroll_px: self.engine.config().raw.view.wheel_scroll_px,
            wheel_zoom_step: self.engine.config().raw.view.wheel_zoom_step,
            pages: vec![DrawPageQuad {
                tile_id,
                rect: Rectangle {
                    x: draw_x,
                    y: draw_y,
                    width: zoomed_w,
                    height: zoomed_h,
                },
                uv_rect: [0.0, 0.0, 1.0, 1.0],
                shader_mode: view.shader,
            }],
            frame_rects: vec![DrawSolidRect {
                rect: Rectangle {
                    x: draw_x,
                    y: draw_y,
                    width: zoomed_w,
                    height: zoomed_h,
                },
                color: ui.palette.page_frame.to_array(),
                border_color: None,
            }],
            overlay_rects: vec![DrawSolidRect {
                rect: Rectangle {
                    x: 0.0,
                    y: 0.0,
                    width: lens_w,
                    height: lens_h,
                },
                color: [0.0, 0.0, 0.0, 0.0],
                border_color: Some(ui.palette.base04.to_array()),
            }],
            gpu_sync: Arc::clone(&self.gpu_sync),
            modifiers: self.modifiers,
            on_interaction: Message::Viewport,
        };

        let lens_box = container(shader(program).width(Length::Fill).height(Length::Fill))
            .width(Length::Fixed(lens_w))
            .height(Length::Fixed(lens_h));

        Some(
            container(lens_box)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding {
                    top: lens_y.max(0.0),
                    right: 0.0,
                    bottom: 0.0,
                    left: lens_x.max(0.0),
                })
                .align_x(Horizontal::Left)
                .align_y(Vertical::Top)
                ._boxed(),
        )
    }
}
