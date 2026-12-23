use std::sync::Arc;

use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{container, row, shader, text};
use iced::{Element, Length, Padding, Rectangle};

use leaf_core::InputMode;
use leaf_core::buffer::Buffer;
use leaf_core::pane::{ComputedLayout, Pane, effective_display_scroll, quantize_zoom_bucket};

use crate::theme::{SPACING_XS, UiTheme, to_iced_color};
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
        let (viewport_width, viewport_height) = pane.last_viewport;
        let (display_scroll_x, display_scroll_y) =
            effective_display_scroll(pane, layout, viewport_width, viewport_height);
        let palette = &ui.palette;
        let font = ui.font();
        let bold_font = ui.bold_font();
        let size = ui.sizes.chrome;
        let hairline = ui.hairline();
        let background = to_iced_color(palette.base01);
        let internal_accent = to_iced_color(palette.base0a);
        let external_accent = to_iced_color(palette.base0d);
        let typed_color = to_iced_color(palette.base04);
        let badge_height = (size * 1.55).round().max(18.0);
        let char_advance = ui.char_advance(size);

        let mut layers = Vec::new();
        for item in hints.matching_items() {
            let is_external =
                matches!(item.link.target, leaf_core::buffer::LinkTarget::External(_));
            let border_color = if is_external {
                external_accent
            } else {
                internal_accent
            };
            let remaining_color = border_color;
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
            let badge_width =
                (item.label.chars().count() as f32 * char_advance + 2.0 * SPACING_XS).ceil();
            let clamped_x = link_x.clamp(
                SPACING_XS,
                (viewport_width - badge_width - SPACING_XS).max(SPACING_XS),
            );
            let clamped_y = link_y.clamp(
                SPACING_XS,
                (viewport_height - badge_height - SPACING_XS).max(SPACING_XS),
            );

            let (typed_part, remaining_part) = match item.label.strip_prefix(&hints.typed) {
                Some(rest) => (hints.typed.as_str(), rest),
                None => ("", item.label.as_str()),
            };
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
                text(remaining_part.to_owned())
                    .font(bold_font)
                    .size(size)
                    .color(remaining_color)
                    .wrapping(text::Wrapping::None),
            );

            let badge = container(label_row)
                .height(Length::Fixed(badge_height))
                .padding([0.0, SPACING_XS])
                .align_y(Vertical::Center)
                .style(move |_| sharp_card_style(background, border_color, hairline));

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
        buffer: &Buffer,
        layout: &ComputedLayout,
        is_focused: bool,
    ) -> Element<'_, Message> {
        let view = pane.effective_view();
        let (viewport_width, viewport_height) = pane.last_viewport;
        let (display_scroll_x, display_scroll_y) =
            effective_display_scroll(pane, layout, viewport_width, viewport_height);

        let bucket = quantize_zoom_bucket(layout.scale, self.engine.scale_factor());
        let epoch = buffer.reload_epoch;
        let frame_rgba = ui.palette.page_frame.to_array();
        let is_dark = view.shader == leaf_core::pane::ShaderMode::Dark;
        let selection_rgb = ui.palette.base0d;
        let active_hit_rgb = ui.palette.base0a;
        let show_search_for_pane = self.engine.search().buffer_id == Some(buffer.id);

        let mut pages = Vec::new();
        let mut frame_rects = Vec::new();
        let mut overlay_rects = Vec::new();

        let start_doc_y = display_scroll_y - 20.0;
        let end_doc_y = display_scroll_y + viewport_height + 20.0;
        let start = layout
            .rows
            .partition_point(|r| r.doc_y + r.height_px < start_doc_y);
        for row in &layout.rows[start..] {
            if row.doc_y > end_doc_y {
                break;
            }
            let row_screen_y_top = row.doc_y - display_scroll_y;

            frame_rects.push(DrawSolidRect {
                rect: Rectangle {
                    x: row.doc_x - display_scroll_x,
                    y: row_screen_y_top,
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
                    .best_available_with_epoch_fallback_cached(
                        buffer.id, epoch, p.page_idx, bucket,
                    );
                let page_x = p.doc_x - display_scroll_x;
                let page_y = p.doc_y - display_scroll_y;
                let page_key = buffer.page_key(p.page_idx);
                let crop_uv = self.engine.page_crop_uv(&page_key);
                pages.push(DrawPageQuad {
                    tile_id,
                    rect: Rectangle {
                        x: page_x,
                        y: page_y,
                        width: p.width_px,
                        height: p.height_px,
                    },
                    uv_rect: crop_uv,
                    shader_mode: view.shader,
                });

                // Preserve embedded images in original colors when Dark/Sepia
                // shader is active and `preserve_images` is enabled.
                self.push_preserved_image_quads(
                    &mut pages,
                    tile_id,
                    buffer.format,
                    &page_key,
                    &view,
                    crop_uv,
                    page_x,
                    page_y,
                    p.width_px,
                    p.height_px,
                );

                // Hovered link visual highlight (`base0D` tint + crisp 1px border).
                if is_focused
                    && let Some((hovered_pane_id, hovered_link)) = &self.engine.hovered_link()
                    && *hovered_pane_id == pane.id
                    && hovered_link.source_page == p.page_idx
                {
                    let r = hovered_link.rect_norm;
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: page_y + r[1] * p.height_px,
                            width: ((r[2] - r[0]) * p.width_px).max(4.0),
                            height: ((r[3] - r[1]) * p.height_px).max(4.0),
                        },
                        color: [selection_rgb.r, selection_rgb.g, selection_rgb.b, 0.20],
                        border_color: Some([
                            selection_rgb.r,
                            selection_rgb.g,
                            selection_rgb.b,
                            0.88,
                        ]),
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

                for r in self
                    .engine
                    .tts_highlight_rects(&buffer.page_key(p.page_idx))
                {
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: page_y + r[1] * p.height_px,
                            width: (r[2] - r[0]) * p.width_px,
                            height: (r[3] - r[1]) * p.height_px,
                        },
                        color: [
                            selection_rgb.r,
                            selection_rgb.g,
                            selection_rgb.b,
                            if is_dark { 0.18 } else { 0.24 },
                        ],
                        border_color: if is_dark {
                            Some([selection_rgb.r, selection_rgb.g, selection_rgb.b, 0.85])
                        } else {
                            None
                        },
                    });
                }

                for (r, diff_kind) in self.engine.diff_rects_for_pane(pane.id, p.page_idx) {
                    let diff_rgb = match diff_kind {
                        leaf_core::engine::sessions::DiffKind::Changed => ui.palette.base0a,
                        leaf_core::engine::sessions::DiffKind::OnlyHere => ui.palette.base0b,
                    };
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: page_y + r[1] * p.height_px,
                            width: (r[2] - r[0]) * p.width_px,
                            height: (r[3] - r[1]) * p.height_px,
                        },
                        color: [diff_rgb.r, diff_rgb.g, diff_rgb.b, 0.22],
                        border_color: Some([diff_rgb.r, diff_rgb.g, diff_rgb.b, 0.70]),
                    });
                }

                for (r, hl_color) in self
                    .engine
                    .colored_highlight_rects_for_page(buffer.id, p.page_idx)
                {
                    let hl_rgb = match hl_color {
                        leaf_core::highlights::HighlightColor::Yellow => ui.palette.base0a,
                        leaf_core::highlights::HighlightColor::Green => ui.palette.base0b,
                        leaf_core::highlights::HighlightColor::Blue => ui.palette.base0d,
                        leaf_core::highlights::HighlightColor::Red => ui.palette.base08,
                        leaf_core::highlights::HighlightColor::Purple => ui.palette.base0e,
                    };
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: page_y + r[1] * p.height_px,
                            width: (r[2] - r[0]) * p.width_px,
                            height: (r[3] - r[1]) * p.height_px,
                        },
                        color: [hl_rgb.r, hl_rgb.g, hl_rgb.b, 0.26],
                        border_color: None,
                    });
                }

                for r in self
                    .engine
                    .selection_line_rects(&buffer.page_key(p.page_idx))
                {
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: page_y + r[1] * p.height_px,
                            width: (r[2] - r[0]) * p.width_px,
                            height: (r[3] - r[1]) * p.height_px,
                        },
                        color: [
                            selection_rgb.r,
                            selection_rgb.g,
                            selection_rgb.b,
                            if is_dark { 0.18 } else { 0.24 },
                        ],
                        border_color: if is_dark {
                            Some([selection_rgb.r, selection_rgb.g, selection_rgb.b, 0.85])
                        } else {
                            None
                        },
                    });
                }

                {
                    let (visual_rects, visual_caret) =
                        self.engine.visual_page_rects(buffer.id, p.page_idx);
                    for r in visual_rects {
                        overlay_rects.push(DrawSolidRect {
                            rect: Rectangle {
                                x: page_x + r[0] * p.width_px,
                                y: page_y + r[1] * p.height_px,
                                width: (r[2] - r[0]) * p.width_px,
                                height: (r[3] - r[1]) * p.height_px,
                            },
                            color: [selection_rgb.r, selection_rgb.g, selection_rgb.b, 0.32],
                            border_color: None,
                        });
                    }
                    if let Some(r) = visual_caret {
                        overlay_rects.push(DrawSolidRect {
                            rect: Rectangle {
                                x: page_x + r[0] * p.width_px,
                                y: page_y + r[1] * p.height_px,
                                width: (r[2] - r[0]) * p.width_px,
                                height: (r[3] - r[1]) * p.height_px,
                            },
                            color: [selection_rgb.r, selection_rgb.g, selection_rgb.b, 0.0],
                            border_color: Some([
                                selection_rgb.r,
                                selection_rgb.g,
                                selection_rgb.b,
                                0.95,
                            ]),
                        });
                    }
                }

                // Dictionary match underline (`2px` base0D).
                for r in self
                    .engine
                    .dict_underline_rects_for_page(pane.id, p.page_idx)
                {
                    let underline_height = 2.0_f32;
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: (page_y + r[3] * p.height_px - underline_height).max(page_y),
                            width: ((r[2] - r[0]) * p.width_px).max(2.0),
                            height: underline_height,
                        },
                        color: [selection_rgb.r, selection_rgb.g, selection_rgb.b, 0.95],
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
                            selection_rgb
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
                    width: viewport_width,
                    height: viewport_height,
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
                    color: [selection_rgb.r, selection_rgb.g, selection_rgb.b, 0.14],
                    border_color: Some([selection_rgb.r, selection_rgb.g, selection_rgb.b, 0.95]),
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
            interactive: self.engine.picker().is_none(),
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

    #[allow(clippy::too_many_arguments)]
    fn push_preserved_image_quads(
        &self,
        pages: &mut Vec<DrawPageQuad>,
        tile_id: Option<leaf_core::render::TileId>,
        format: leaf_core::buffer::DocFormat,
        page_key: &leaf_core::buffer::PageKey,
        view: &leaf_core::config::PaneViewSettings,
        crop_uv: [f32; 4],
        page_x: f32,
        page_y: f32,
        page_width: f32,
        page_height: f32,
    ) {
        if view.shader == leaf_core::pane::ShaderMode::None
            || !view.preserve_images
            || format == leaf_core::buffer::DocFormat::Cbz
        {
            return;
        }
        let Some(images) = self.engine.cached_page_images(page_key) else {
            return;
        };
        let [cx, cy, cw, ch] = crop_uv;
        let cw = cw.max(1e-4);
        let ch = ch.max(1e-4);
        for &[ix0, iy0, ix1, iy1] in images {
            let vx0 = ix0.max(cx);
            let vy0 = iy0.max(cy);
            let vx1 = ix1.min(cx + cw);
            let vy1 = iy1.min(cy + ch);
            if vx1 <= vx0 + 1e-4 || vy1 <= vy0 + 1e-4 {
                continue;
            }
            let rx0 = (vx0 - cx) / cw;
            let ry0 = (vy0 - cy) / ch;
            let rw = (vx1 - vx0) / cw;
            let rh = (vy1 - vy0) / ch;
            pages.push(DrawPageQuad {
                tile_id,
                rect: Rectangle {
                    x: page_x + rx0 * page_width,
                    y: page_y + ry0 * page_height,
                    width: rw * page_width,
                    height: rh * page_height,
                },
                uv_rect: [vx0, vy0, vx1 - vx0, vy1 - vy0],
                shader_mode: leaf_core::pane::ShaderMode::None,
            });
        }
    }

    pub(super) fn view_magnify_lens(
        &self,
        ui: &UiTheme,
        pane: &Pane,
        buffer: &Buffer,
        layout: &ComputedLayout,
        magnify: &leaf_core::pane::MagnifyState,
    ) -> Option<Element<'_, Message>> {
        let view = pane.effective_view();
        let (viewport_width, viewport_height) = pane.last_viewport;
        let (display_scroll_x, display_scroll_y) =
            effective_display_scroll(pane, layout, viewport_width, viewport_height);
        let [lens_x, lens_y, lens_width, lens_height] =
            magnify.lens_rect_in_pane(viewport_width, viewport_height);
        // Anchor on the lens box's clamped centre, not the raw reticle:
        // at pane edges the box is displaced inward.
        let (center_x, center_y) = (lens_x + lens_width * 0.5, lens_y + lens_height * 0.5);
        let target_page =
            layout.page_at_doc_point(display_scroll_x + center_x, display_scroll_y + center_y)?;

        let px = target_page.doc_x - display_scroll_x;
        let py = target_page.doc_y - display_scroll_y;
        let nx = ((center_x - px) / target_page.width_px.max(1.0)).clamp(0.0, 1.0);
        let ny = ((center_y - py) / target_page.height_px.max(1.0)).clamp(0.0, 1.0);

        let zoomed_width = target_page.width_px * magnify.zoom_factor;
        let zoomed_height = target_page.height_px * magnify.zoom_factor;
        let draw_x = lens_width * 0.5 - nx * zoomed_width;
        let draw_y = lens_height * 0.5 - ny * zoomed_height;

        let magnify_bucket = quantize_zoom_bucket(
            layout.scale * magnify.zoom_factor,
            self.engine.scale_factor(),
        );
        let tile_id = self
            .engine
            .tiles()
            .best_available_with_epoch_fallback_cached(
                buffer.id,
                buffer.reload_epoch,
                target_page.page_idx,
                magnify_bucket,
            );

        let page_key = buffer.page_key(target_page.page_idx);
        let crop_uv = self.engine.page_crop_uv(&page_key);
        let mut pages = vec![DrawPageQuad {
            tile_id,
            rect: Rectangle {
                x: draw_x,
                y: draw_y,
                width: zoomed_width,
                height: zoomed_height,
            },
            uv_rect: crop_uv,
            shader_mode: view.shader,
        }];
        self.push_preserved_image_quads(
            &mut pages,
            tile_id,
            buffer.format,
            &page_key,
            &view,
            crop_uv,
            draw_x,
            draw_y,
            zoomed_width,
            zoomed_height,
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
            pages,
            frame_rects: vec![DrawSolidRect {
                rect: Rectangle {
                    x: draw_x,
                    y: draw_y,
                    width: zoomed_width,
                    height: zoomed_height,
                },
                color: ui.palette.page_frame.to_array(),
                border_color: None,
            }],
            overlay_rects: vec![DrawSolidRect {
                rect: Rectangle {
                    x: 0.0,
                    y: 0.0,
                    width: lens_width,
                    height: lens_height,
                },
                color: [0.0, 0.0, 0.0, 0.0],
                border_color: Some(ui.palette.base04.to_array()),
            }],
            gpu_sync: Arc::clone(&self.gpu_sync),
            modifiers: self.modifiers,
            on_interaction: Message::Viewport,
        };

        let lens_box = container(shader(program).width(Length::Fill).height(Length::Fill))
            .width(Length::Fixed(lens_width))
            .height(Length::Fixed(lens_height));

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
