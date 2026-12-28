use std::sync::Arc;

use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{container, shader};
use iced::{Element, Length, Padding, Rectangle};

use leaf_core::InputMode;
use leaf_core::buffer::Buffer;
use leaf_core::pane::{ComputedLayout, Pane, effective_display_scroll, quantize_zoom_bucket};

use crate::theme::{SPACING_XS, UiTheme};
use crate::viewport::{DrawPageQuad, DrawSolidRect, ViewportProgram};
use crate::widgets::link_hint_badge;

use super::{LeafApp, Message};

impl LeafApp {
    fn trace_tile(
        ctx: &str,
        buffer: &Buffer,
        page: u32,
        want_bucket: u16,
        tile_id: Option<leaf_core::render::TileId>,
    ) {
        let want_epoch = buffer.reload_epoch;
        match tile_id {
            None => tracing::trace!(
                buffer_id = ?buffer.id, page, epoch = ?want_epoch, zoom_bucket = want_bucket,
                "{ctx} tile miss"
            ),
            Some(tid) if tid.reload_epoch != want_epoch || tid.zoom_bucket != want_bucket => {
                tracing::trace!(
                    buffer_id = ?buffer.id, page, want_epoch = ?want_epoch, want_bucket,
                    got_epoch = ?tid.reload_epoch, got_bucket = tid.zoom_bucket,
                    "{ctx} tile fallback"
                );
            }
            Some(_) => {}
        }
    }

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
        let size = ui.sizes.chrome;
        let badge_height = (size * 1.55).round().max(18.0);
        let char_advance = ui.char_advance(size);

        let mut layers = Vec::new();
        for item in hints.matching_items() {
            let is_external =
                matches!(item.link.target, leaf_core::buffer::LinkTarget::External(_));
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
            let crop_uv = pane
                .buffer_id
                .and_then(|id| self.engine.buffers().get(id))
                .map(|b| self.engine.page_crop_uv(&b.page_key(item.link.source_page)))
                .unwrap_or([0.0, 0.0, 1.0, 1.0]);
            let r = leaf_core::engine::AppState::map_norm_rect_through_crop(
                item.link.rect_norm,
                crop_uv,
            );
            let link_x = px + r[0] * page_pos.width_px;
            let link_y = py + r[1] * page_pos.height_px;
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

            let badge = link_hint_badge(ui, &item.label, &hints.typed, is_external);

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
                let page_key = buffer.page_key(p.page_idx);
                let crop_uv = self.engine.page_crop_uv(&page_key);
                let page_bucket = quantize_zoom_bucket(
                    layout.scale * self.engine.page_crop_scale(&page_key),
                    self.engine.scale_factor(),
                );
                let tile_id = self
                    .engine
                    .tiles()
                    .best_available_with_epoch_fallback_cached(
                        buffer.id,
                        epoch,
                        p.page_idx,
                        page_bucket,
                    );
                Self::trace_tile("document", buffer, p.page_idx, page_bucket, tile_id);
                let page_x = p.doc_x - display_scroll_x;
                let page_y = p.doc_y - display_scroll_y;
                let page_rect = Rectangle {
                    x: page_x,
                    y: page_y,
                    width: p.width_px,
                    height: p.height_px,
                };
                let norm_rect = |r: [f32; 4], min_dim: f32| {
                    let mr = leaf_core::engine::AppState::map_norm_rect_through_crop(r, crop_uv);
                    Rectangle {
                        x: page_x + mr[0] * p.width_px,
                        y: page_y + mr[1] * p.height_px,
                        width: ((mr[2] - mr[0]) * p.width_px).max(min_dim),
                        height: ((mr[3] - mr[1]) * p.height_px).max(min_dim),
                    }
                };
                let rgba = |c: leaf_core::config::RgbColor, a: f32| [c.r, c.g, c.b, a];
                pages.push(DrawPageQuad {
                    tile_id,
                    rect: page_rect,
                    uv_rect: crop_uv,
                    shader_mode: view.shader,
                    skip_placeholder: false,
                });

                pages.extend(self.preserved_image_quads(
                    tile_id,
                    buffer.format,
                    &page_key,
                    &view,
                    crop_uv,
                    page_rect,
                ));

                if is_focused
                    && let Some((hovered_pane_id, hovered_link)) = &self.engine.hovered_link()
                    && *hovered_pane_id == pane.id
                    && hovered_link.source_page == p.page_idx
                {
                    overlay_rects.push(DrawSolidRect {
                        rect: norm_rect(hovered_link.rect_norm, 4.0),
                        color: rgba(selection_rgb, 0.20),
                        border_color: Some(rgba(selection_rgb, 0.88)),
                    });
                }

                if is_focused
                    && self.engine.mode() == InputMode::LinkHints
                    && let Some(hints) = &self.engine.link_hints()
                    && hints.pane_id == pane.id
                {
                    for item in hints.matching_items() {
                        if item.link.source_page == p.page_idx {
                            overlay_rects.push(DrawSolidRect {
                                rect: norm_rect(item.link.rect_norm, 4.0),
                                color: rgba(active_hit_rgb, 0.14),
                                border_color: Some(rgba(active_hit_rgb, 0.90)),
                            });
                        }
                    }
                }

                let sel_color = rgba(selection_rgb, if is_dark { 0.18 } else { 0.24 });
                let sel_border = is_dark.then(|| rgba(selection_rgb, 0.85));
                for r in self.engine.tts_highlight_rects(&page_key) {
                    overlay_rects.push(DrawSolidRect {
                        rect: norm_rect(r, 0.0),
                        color: sel_color,
                        border_color: sel_border,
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
                        rect: norm_rect(r, 0.0),
                        color: rgba(hl_rgb, 0.26),
                        border_color: None,
                    });
                }

                for r in self.engine.selection_line_rects(&page_key) {
                    overlay_rects.push(DrawSolidRect {
                        rect: norm_rect(r, 0.0),
                        color: sel_color,
                        border_color: sel_border,
                    });
                }

                let (visual_rects, visual_caret) =
                    self.engine.visual_page_rects(buffer.id, p.page_idx);
                for r in visual_rects {
                    overlay_rects.push(DrawSolidRect {
                        rect: norm_rect(r, 0.0),
                        color: rgba(selection_rgb, 0.32),
                        border_color: None,
                    });
                }
                if let Some(r) = visual_caret {
                    overlay_rects.push(DrawSolidRect {
                        rect: norm_rect(r, 0.0),
                        color: rgba(selection_rgb, 0.0),
                        border_color: Some(rgba(selection_rgb, 0.95)),
                    });
                }

                for r in self
                    .engine
                    .dict_underline_rects_for_page(pane.id, p.page_idx)
                {
                    let mr = leaf_core::engine::AppState::map_norm_rect_through_crop(r, crop_uv);
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + mr[0] * p.width_px,
                            y: (page_y + mr[3] * p.height_px - 2.0).max(page_y),
                            width: ((mr[2] - mr[0]) * p.width_px).max(2.0),
                            height: 2.0,
                        },
                        color: rgba(selection_rgb, 0.95),
                        border_color: None,
                    });
                }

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
                        let alpha = match (is_dark, is_active_hit) {
                            (true, true) => 0.22,
                            (true, false) => 0.14,
                            (false, true) => 0.36,
                            (false, false) => 0.22,
                        };
                        let border_color = match (is_dark, is_active_hit) {
                            (true, true) => Some(rgba(c, 0.95)),
                            (true, false) => Some(rgba(c, 0.72)),
                            (false, true) => Some(rgba(c, 0.90)),
                            (false, false) => None,
                        };
                        for r in &hit.line_rects {
                            overlay_rects.push(DrawSolidRect {
                                rect: norm_rect(*r, 0.0),
                                color: rgba(c, alpha),
                                border_color,
                            });
                        }
                    }
                }
            }
        }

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

        let mut program = ViewportProgram::from_palette(
            pane.id,
            &ui.palette,
            ui.palette.base00,
            Arc::clone(&self.gpu_sync),
            self.modifiers,
            Message::Viewport,
        );
        program.interactive = self.engine.picker().is_none();
        program.is_focused = is_focused;
        program.over_link = over_link;
        program.is_region_select = is_region_select;
        program.wheel_scroll_px = self.engine.config().raw.view.wheel_scroll_px;
        program.wheel_zoom_step = self.engine.config().raw.view.wheel_zoom_step;
        program.pages = pages;
        program.frame_rects = frame_rects;
        program.overlay_rects = overlay_rects;

        shader(program)
            .width(Length::Fill)
            .height(Length::Fill)
            ._boxed()
    }

    /// Quads that redraw embedded images uninverted over a shader-tinted page.
    pub(super) fn preserved_image_quads(
        &self,
        tile_id: Option<leaf_core::render::TileId>,
        format: leaf_core::buffer::DocFormat,
        page_key: &leaf_core::buffer::PageKey,
        view: &leaf_core::config::PaneViewSettings,
        crop_uv: [f32; 4],
        page_rect: Rectangle,
    ) -> Vec<DrawPageQuad> {
        let Rectangle {
            x: page_x,
            y: page_y,
            width: page_width,
            height: page_height,
        } = page_rect;
        let mut pages = Vec::new();
        if tile_id.is_none()
            || view.shader == leaf_core::pane::ShaderMode::None
            || !view.preserve_images
            || format == leaf_core::buffer::DocFormat::Cbz
        {
            return pages;
        }
        let Some(images) = self.engine.cached_page_images(page_key) else {
            return pages;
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
                skip_placeholder: true,
            });
        }
        pages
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
        // Anchor on the lens box's clamped centre; at pane edges the box is displaced inward.
        let (center_x, center_y) = (lens_x + lens_width * 0.5, lens_y + lens_height * 0.5);
        let Some(target_page) =
            layout.page_at_doc_point(display_scroll_x + center_x, display_scroll_y + center_y)
        else {
            tracing::trace!(
                buffer_id = ?buffer.id,
                doc_x = display_scroll_x + center_x,
                doc_y = display_scroll_y + center_y,
                "magnify lens skipped: no page at doc point"
            );
            return None;
        };

        let px = target_page.doc_x - display_scroll_x;
        let py = target_page.doc_y - display_scroll_y;
        let nx = ((center_x - px) / target_page.width_px.max(1.0)).clamp(0.0, 1.0);
        let ny = ((center_y - py) / target_page.height_px.max(1.0)).clamp(0.0, 1.0);

        let zoomed_width = target_page.width_px * magnify.zoom_factor;
        let zoomed_height = target_page.height_px * magnify.zoom_factor;
        let draw_x = lens_width * 0.5 - nx * zoomed_width;
        let draw_y = lens_height * 0.5 - ny * zoomed_height;

        let page_key = buffer.page_key(target_page.page_idx);
        let magnify_bucket = quantize_zoom_bucket(
            layout.scale * self.engine.page_crop_scale(&page_key) * magnify.zoom_factor,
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
        Self::trace_tile(
            "magnify lens",
            buffer,
            target_page.page_idx,
            magnify_bucket,
            tile_id,
        );
        let draw_rect = Rectangle {
            x: draw_x,
            y: draw_y,
            width: zoomed_width,
            height: zoomed_height,
        };
        let page_key = buffer.page_key(target_page.page_idx);
        let crop_uv = self.engine.page_crop_uv(&page_key);
        let mut pages = vec![DrawPageQuad {
            tile_id,
            rect: draw_rect,
            uv_rect: crop_uv,
            shader_mode: view.shader,
            skip_placeholder: false,
        }];
        pages.extend(self.preserved_image_quads(
            tile_id,
            buffer.format,
            &page_key,
            &view,
            crop_uv,
            draw_rect,
        ));

        let mut program = ViewportProgram::from_palette(
            pane.id,
            &ui.palette,
            ui.palette.base00,
            Arc::clone(&self.gpu_sync),
            self.modifiers,
            Message::Viewport,
        );
        program.wheel_scroll_px = self.engine.config().raw.view.wheel_scroll_px;
        program.wheel_zoom_step = self.engine.config().raw.view.wheel_zoom_step;
        program.pages = pages;
        program.frame_rects = vec![DrawSolidRect {
            rect: draw_rect,
            color: ui.palette.page_frame.to_array(),
            border_color: None,
        }];
        program.overlay_rects = vec![DrawSolidRect {
            rect: Rectangle {
                x: 0.0,
                y: 0.0,
                width: lens_width,
                height: lens_height,
            },
            color: [0.0, 0.0, 0.0, 0.0],
            border_color: Some(ui.palette.base04.to_array()),
        }];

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
