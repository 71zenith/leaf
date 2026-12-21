use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::keyboard::Modifiers;
use iced::widget::{column, container, mouse_area, row, shader, space, text};
use iced::{Element, Length, Padding, Rectangle};

use leaf_core::float::{
    DictRenderLine, FLOAT_VISIBLE_DICT_LINES, FLOAT_VISIBLE_FOOTNOTE_LINES,
    FLOAT_VISIBLE_PIPE_LINES, FloatPayload, FloatSurfaceState, SETTINGS_MENU_ACTIONS,
    build_dict_render_lines,
};
use leaf_core::pane::ShaderMode;
use leaf_core::render::TileId;

use super::{sharp_card_style, solid_fill};
use crate::theme::{SPACING_LG, SPACING_MD, SPACING_SM, SPACING_XS, UiTheme, to_iced_color};
use crate::viewport::{
    DrawPageQuad, DrawSolidRect, SharedGpuSync, ViewportInteraction, ViewportProgram,
};

#[allow(clippy::too_many_arguments)]
pub fn floating_surface_card<'a, M: Clone + 'static>(
    ui: &UiTheme,
    float_state: &FloatSurfaceState,
    pane_size: (f32, f32),
    peek_tile_id: Option<TileId>,
    peek_page_aspect: Option<f32>,
    pane_shader: ShaderMode,
    wheel_scroll_px: f32,
    wheel_zoom_step: f32,
    gpu_sync: SharedGpuSync,
    modifiers: Modifiers,
    on_viewport: fn(ViewportInteraction) -> M,
    on_enter: M,
    on_exit: M,
    on_promote: M,
    on_settings: fn(&'static str) -> M,
    on_dict_entry: fn(usize) -> M,
) -> Element<'a, M> {
    let palette = &ui.palette;
    let hairline = ui.hairline();
    let font = ui.font();
    let bold_font = ui.bold_font();
    let background = to_iced_color(palette.base01);
    let border_color = to_iced_color(palette.border_strong);
    let sep_color = to_iced_color(palette.base03);
    let title_color = to_iced_color(palette.base05);
    let body_color = to_iced_color(palette.base05);

    let [float_x, float_y, float_w, float_h] =
        float_state.compute_rect_in_pane(pane_size.0, pane_size.1);
    let header_h = ui.float_header_height();
    let inner_w = (float_w - hairline * 2.0).max(40.0);
    let body_h = (float_h - header_h - hairline * 2.0).max(40.0);

    let max_header_chars = ((inner_w - SPACING_MD * 2.0).max(40.0)
        / ui.char_advance(ui.sizes.which_key))
    .floor()
    .max(8.0) as usize;
    let header_title = super::truncate_ellipsis(&float_state.title(), max_header_chars);
    let header = container(
        text(header_title)
            .font(bold_font)
            .size(ui.sizes.which_key)
            .color(title_color)
            .wrapping(text::Wrapping::None),
    )
    .width(Length::Fill)
    .height(Length::Fixed(header_h))
    .padding([0.0, SPACING_MD])
    .align_y(Vertical::Center)
    .clip(true);

    let header_div = super::hairline_h(sep_color, hairline);

    let body: Element<'a, M> = match &float_state.payload {
        FloatPayload::PdfLinkPeek { norm_x, norm_y, .. } => {
            // Crop window must match the card rect's aspect in page space,
            // otherwise the texture is stretched. Start from a 20%-height
            let rect_aspect = (inner_w / body_h.max(1.0)).max(0.01);
            let page_aspect = peek_page_aspect.unwrap_or(1.0).max(0.01);
            let mut uv_h = 0.20_f32;
            let mut uv_w = uv_h * rect_aspect / page_aspect;
            if uv_w > 1.0 {
                uv_w = 1.0;
                uv_h = page_aspect / rect_aspect;
            }
            let uv_x = (*norm_x - uv_w * 0.5).clamp(0.0, 1.0 - uv_w);
            let uv_y = (*norm_y - uv_h * 0.5).clamp(0.0, 1.0 - uv_h);
            let frame_rgba = palette.page_frame.to_array();
            let program = ViewportProgram {
                pane_id: float_state.pane_id,
                interactive: false,
                is_focused: false,
                over_link: false,
                is_region_select: false,
                void_color: palette.base01,
                dark_paper: palette.dark_paper,
                dark_ink: palette.base05,
                sepia_paper: palette.sepia_paper,
                sepia_ink: palette.sepia_ink,
                wheel_scroll_px,
                wheel_zoom_step,
                pages: vec![DrawPageQuad {
                    tile_id: peek_tile_id,
                    rect: Rectangle {
                        x: 0.0,
                        y: 0.0,
                        width: inner_w,
                        height: body_h,
                    },
                    uv_rect: [uv_x, uv_y, uv_w, uv_h],
                    shader_mode: pane_shader,
                }],
                frame_rects: vec![DrawSolidRect {
                    rect: Rectangle {
                        x: 0.0,
                        y: 0.0,
                        width: inner_w,
                        height: body_h,
                    },
                    color: frame_rgba,
                    border_color: None,
                }],
                overlay_rects: Vec::new(),
                gpu_sync,
                modifiers,
                on_interaction: on_viewport,
            };
            container(shader(program).width(Length::Fill).height(Length::Fill))
                .width(Length::Fill)
                .height(Length::Fixed(body_h))
                ._boxed()
        }
        FloatPayload::EpubFootnote {
            plain_text,
            scroll_line,
            ..
        } => {
            let lines: Vec<&str> = plain_text.lines().collect();
            let start = (*scroll_line).min(lines.len());
            let end = (start + FLOAT_VISIBLE_FOOTNOTE_LINES).min(lines.len());
            let visible = if lines.is_empty() {
                plain_text.clone()
            } else {
                lines[start..end].join("\n")
            };
            container(
                text(visible)
                    .font(font)
                    .size(ui.sizes.which_key)
                    .color(body_color),
            )
            .width(Length::Fill)
            .height(Length::Shrink)
            .padding([SPACING_SM, SPACING_MD])
            ._boxed()
        }
        FloatPayload::PipeOutput {
            lines, scroll_line, ..
        } => {
            let start = (*scroll_line).min(lines.len());
            let end = (start + FLOAT_VISIBLE_PIPE_LINES).min(lines.len());
            let visible = if lines.is_empty() {
                "(empty output)".to_owned()
            } else {
                lines[start..end].join("\n")
            };
            container(
                text(visible)
                    .font(font)
                    .size(ui.sizes.which_key)
                    .color(body_color),
            )
            .width(Length::Fill)
            .height(Length::Shrink)
            .padding([SPACING_SM, SPACING_MD])
            ._boxed()
        }
        FloatPayload::SettingsMenu {
            selected,
            shader,
            zoom,
            spread,
            rtl,
            paged,
            smooth,
            zen,
        } => {
            let label_color = to_iced_color(palette.base04);
            let value_color = to_iced_color(palette.base0d);
            // Selected row = active emphasis (base06), not the blue
            // reserved for values/links (AGENTS.md palette rule).
            let selected_color = to_iced_color(palette.base06);
            let on_off = |b: bool| if b { "ON" } else { "OFF" };
            // Row actions come from core's SETTINGS_MENU_ACTIONS by
            // position — the widget only supplies labels/values, so
            // keyboard and mouse dispatch can never drift apart.
            let rows: [(&str, String); 10] = [
                ("Shader", shader.clone()),
                ("Zoom", zoom.clone()),
                ("Spread", on_off(*spread).to_owned()),
                ("Direction", if *rtl { "RTL" } else { "LTR" }.to_owned()),
                (
                    "Scroll mode",
                    if *paged { "PAGED" } else { "CONTINUOUS" }.to_owned(),
                ),
                ("Smooth scroll", on_off(*smooth).to_owned()),
                ("Zen", on_off(*zen).to_owned()),
                ("Table of contents", String::new()),
                ("Recent files", String::new()),
                ("Command palette", String::new()),
            ];
            debug_assert_eq!(rows.len(), SETTINGS_MENU_ACTIONS.len());
            let mut col = column![].spacing(2.0).width(Length::Fill);
            let selected_bg = to_iced_color(palette.base02);
            for (row_idx, (label, value)) in rows.into_iter().enumerate() {
                let action = SETTINGS_MENU_ACTIONS[row_idx];
                let is_selected = row_idx == *selected;
                let row_label_color = if is_selected {
                    selected_color
                } else {
                    label_color
                };
                let r = row![
                    container(
                        text(label.to_owned())
                            .font(font)
                            .size(ui.sizes.which_key)
                            .color(row_label_color)
                            .wrapping(text::Wrapping::None),
                    )
                    .width(Length::Fill)
                    .clip(true)
                    ._boxed(),
                    text(value)
                        .font(bold_font)
                        .size(ui.sizes.which_key)
                        .color(value_color)
                        .wrapping(text::Wrapping::None)
                        ._boxed(),
                ]
                .spacing(SPACING_MD)
                .align_y(Vertical::Center)
                .width(Length::Fill);
                col = col.push(
                    mouse_area(
                        container(r)
                            .padding([SPACING_SM, SPACING_MD])
                            .width(Length::Fill)
                            .clip(true)
                            .style(move |_| {
                                if is_selected {
                                    solid_fill(selected_bg)
                                } else {
                                    container::Style::default()
                                }
                            }),
                    )
                    .on_press(on_settings(action))
                    ._boxed(),
                );
            }
            container(col).padding([SPACING_SM, 0.0])._boxed()
        }
        FloatPayload::Dictionary {
            result,
            scroll_line,
            active_entry,
            ..
        } => {
            let muted_color = to_iced_color(palette.base04);
            let dim_color = to_iced_color(palette.base03);
            let accent_color = to_iced_color(palette.base0d);
            let heading_color = to_iced_color(palette.base06);
            let body_padding_horizontal = SPACING_LG;
            let body_padding_vertical = SPACING_MD;
            let content_w = (inner_w - body_padding_horizontal * 2.0).max(40.0);
            let wrap_cols = (content_w / ui.char_advance(ui.sizes.which_key))
                .floor()
                .max(20.0) as usize;

            let (lines, _starts) = build_dict_render_lines(result, wrap_cols);
            let max_scroll = lines.len().saturating_sub(FLOAT_VISIBLE_DICT_LINES);
            let start = (*scroll_line).min(max_scroll);
            let end = (start + FLOAT_VISIBLE_DICT_LINES).min(lines.len());

            let mut list_column = column![].spacing(3.0).width(Length::Fill);
            for line in &lines[start..end] {
                match line {
                    DictRenderLine::Divider => {
                        let divider = container(super::hairline_h(sep_color, hairline))
                            .padding([SPACING_XS, 0.0])
                            .width(Length::Fill);
                        list_column = list_column.push(divider._boxed());
                    }
                    DictRenderLine::EntryHeader {
                        entry_idx,
                        expression,
                        reading,
                        freq_badge,
                    } => {
                        let is_active = *entry_idx == *active_entry;
                        let expr_color = if is_active {
                            accent_color
                        } else {
                            heading_color
                        };
                        let freq_str = freq_badge
                            .as_ref()
                            .map(|f| {
                                if f.chars().all(|c| c.is_ascii_digit()) {
                                    format!("[#{f}]")
                                } else {
                                    format!("[{f}]")
                                }
                            })
                            .unwrap_or_default();
                        let reserved_freq = if freq_str.is_empty() {
                            0usize
                        } else {
                            freq_str.chars().count() + 2
                        };
                        let reading_clean = if reading.is_empty() || reading == expression {
                            String::new()
                        } else {
                            format!("  {reading}")
                        };
                        let avail_head_chars = wrap_cols.saturating_sub(reserved_freq).max(8);
                        let expr_trunc = super::truncate_ellipsis(expression, avail_head_chars);
                        let rem_chars = avail_head_chars.saturating_sub(expr_trunc.chars().count());
                        let reading_trunc = if rem_chars > 3 && !reading_clean.is_empty() {
                            super::truncate_ellipsis(&reading_clean, rem_chars)
                        } else {
                            String::new()
                        };

                        let mut hrow = row![
                            text(expr_trunc)
                                .font(bold_font)
                                .size(ui.sizes.header_title)
                                .color(expr_color)
                                .wrapping(text::Wrapping::None)
                                ._boxed(),
                        ]
                        .align_y(Vertical::Center)
                        .width(Length::Fill);
                        if !reading_trunc.is_empty() {
                            hrow = hrow.push(
                                text(reading_trunc)
                                    .font(font)
                                    .size(ui.sizes.which_key)
                                    .color(muted_color)
                                    .wrapping(text::Wrapping::None)
                                    ._boxed(),
                            );
                        }
                        hrow = hrow.push(space::horizontal().width(Length::Fill)._boxed());
                        if !freq_str.is_empty() {
                            hrow = hrow.push(
                                text(freq_str)
                                    .font(font)
                                    .size(ui.sizes.statusline)
                                    .color(muted_color)
                                    .wrapping(text::Wrapping::None)
                                    ._boxed(),
                            );
                        }
                        list_column = list_column.push(
                            mouse_area(container(hrow).width(Length::Fill).clip(true))
                                .on_press(on_dict_entry(*entry_idx))
                                ._boxed(),
                        );
                    }
                    DictRenderLine::Inflection(reason) => {
                        let inf = super::truncate_ellipsis(reason, wrap_cols);
                        list_column = list_column.push(
                            container(
                                text(inf)
                                    .font(font)
                                    .size(ui.sizes.statusline)
                                    .color(muted_color)
                                    .wrapping(text::Wrapping::None),
                            )
                            .width(Length::Fill)
                            .clip(true)
                            ._boxed(),
                        );
                    }
                    DictRenderLine::DictHeader { title, tags } => {
                        let tag_chars = tags.chars().count();
                        let max_title = wrap_cols.saturating_sub(tag_chars + 2).max(8);
                        let t_trunc = super::truncate_ellipsis(title, max_title);
                        let mut drow = row![
                            text(t_trunc)
                                .font(bold_font)
                                .size(ui.sizes.float_footer)
                                .color(muted_color)
                                .wrapping(text::Wrapping::None)
                                ._boxed(),
                            space::horizontal().width(Length::Fill)._boxed(),
                        ]
                        .align_y(Vertical::Center)
                        .width(Length::Fill);
                        if !tags.is_empty() {
                            let tags_trunc = super::truncate_ellipsis(tags, wrap_cols / 2);
                            drow = drow.push(
                                text(tags_trunc)
                                    .font(font)
                                    .size(ui.sizes.float_footer)
                                    .color(dim_color)
                                    .wrapping(text::Wrapping::None)
                                    ._boxed(),
                            );
                        }
                        list_column = list_column.push(
                            container(drow)
                                .width(Length::Fill)
                                .padding([2.0, 0.0])
                                .clip(true)
                                ._boxed(),
                        );
                    }
                    DictRenderLine::Gloss(gloss_line) => {
                        list_column = list_column.push(
                            container(
                                text(gloss_line.clone())
                                    .font(font)
                                    .size(ui.sizes.which_key)
                                    .color(body_color)
                                    .wrapping(text::Wrapping::None),
                            )
                            .width(Length::Fill)
                            .clip(true)
                            ._boxed(),
                        );
                    }
                }
            }

            container(list_column)
                .width(Length::Fill)
                .height(Length::Shrink)
                .clip(true)
                .padding([body_padding_vertical, body_padding_horizontal])
                ._boxed()
        }
    };

    let card_h = match &float_state.payload {
        FloatPayload::PdfLinkPeek { .. } => Length::Fixed(float_h),
        FloatPayload::EpubFootnote { .. }
        | FloatPayload::PipeOutput { .. }
        | FloatPayload::Dictionary { .. }
        | FloatPayload::SettingsMenu { .. } => Length::Shrink,
    };

    let card_column = column![header, header_div, body];

    let card = container(card_column)
        .width(Length::Fixed(float_w))
        .height(card_h)
        .clip(true)
        .style(move |_| sharp_card_style(background, border_color, hairline));

    let interactive_card = mouse_area(card)
        .on_enter(on_enter)
        .on_exit(on_exit)
        .on_press(on_promote);

    container(interactive_card)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            top: float_y.max(0.0),
            right: 0.0,
            bottom: 0.0,
            left: float_x.max(0.0),
        })
        .align_x(Horizontal::Left)
        .align_y(Vertical::Top)
        ._boxed()
}
