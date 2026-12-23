use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::keyboard::Modifiers;
use iced::widget::{column, container, mouse_area, row, shader, space, text};
use iced::{Element, Length, Padding, Rectangle};

use leaf_core::float::{
    DictRenderLine, FLOAT_VISIBLE_DICT_LINES, FloatPayload, FloatSurfaceState,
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
        / ui.char_advance(ui.sizes.overlay))
    .floor()
    .max(8.0) as usize;
    let header_title = super::truncate_ellipsis(&float_state.title(), max_header_chars);
    let header = container(
        text(header_title)
            .font(bold_font)
            .size(ui.sizes.overlay)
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
        FloatPayload::TextCard {
            lines,
            full_text,
            scroll_line,
            visible_lines,
            jump_target,
            ..
        } => {
            let start = (*scroll_line).min(lines.len());
            let end = (start + *visible_lines).min(lines.len());
            let visible = if lines.is_empty() {
                if jump_target.is_some() {
                    full_text.clone()
                } else {
                    "(empty output)".to_owned()
                }
            } else {
                lines[start..end].join("\n")
            };
            container(
                text(visible)
                    .font(font)
                    .size(ui.sizes.overlay)
                    .color(body_color),
            )
            .width(Length::Fill)
            .height(Length::Shrink)
            .padding([SPACING_SM, SPACING_MD])
            ._boxed()
        }
        FloatPayload::SettingsMenu {
            selected,
            rows,
            tts,
        } => {
            let label_color = to_iced_color(palette.base04);
            let section_color = to_iced_color(palette.base04);
            let value_color = to_iced_color(palette.base0d);
            let divider_color = to_iced_color(palette.base03);
            let button_bg = to_iced_color(palette.base02);
            // Selected row = active emphasis (base06), not the blue
            // reserved for values/links (AGENTS.md palette rule).
            let selected_color = to_iced_color(palette.base06);
            let hairline = ui.hairline();
            let mut col = column![].spacing(1.0).width(Length::Fill);

            let make_divider = || {
                container(space::horizontal().height(Length::Fixed(hairline)))
                    .width(Length::Fill)
                    .height(Length::Fixed(hairline))
                    .style(move |_| solid_fill(divider_color))
                    ._boxed()
            };
            let make_section_header = |title: &'static str| {
                container(
                    text(title)
                        .font(bold_font)
                        .size(ui.sizes.caption)
                        .color(section_color)
                        .wrapping(text::Wrapping::None),
                )
                .padding([SPACING_XS, SPACING_MD])
                .width(Length::Fill)
                ._boxed()
            };
            let make_btn = |lbl: String, action: &'static str, accent: bool, fill: bool| {
                let fg = if accent { value_color } else { selected_color };
                let btn_container = container(
                    text(lbl)
                        .font(bold_font)
                        .size(ui.sizes.caption)
                        .color(fg)
                        .wrapping(text::Wrapping::None),
                )
                .padding([SPACING_XS, SPACING_SM])
                .align_x(Horizontal::Center)
                .width(if fill { Length::Fill } else { Length::Shrink })
                .style(move |_| sharp_card_style(button_bg, divider_color, hairline));
                mouse_area(btn_container)
                    .on_press(on_settings(action))
                    ._boxed()
            };

            for (row_idx, item) in rows.iter().enumerate() {
                if let Some(sec) = item.section {
                    if row_idx > 0 {
                        col = col.push(
                            container(make_divider())
                                .padding([SPACING_XS, 0.0])
                                .width(Length::Fill)
                                ._boxed(),
                        );
                    }
                    col = col.push(make_section_header(sec));
                }
                let action = item.action;
                let is_selected = row_idx == *selected;
                let row_label_color = if is_selected {
                    selected_color
                } else {
                    label_color
                };
                let r = row![
                    container(
                        text(item.label)
                            .font(font)
                            .size(ui.sizes.overlay)
                            .color(row_label_color)
                            .wrapping(text::Wrapping::None),
                    )
                    .width(Length::Fill)
                    .clip(true)
                    ._boxed(),
                    text(item.value.clone())
                        .font(bold_font)
                        .size(ui.sizes.overlay)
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
                            .padding([SPACING_XS, SPACING_MD])
                            .width(Length::Fill)
                            .clip(true)
                            .style(move |_| {
                                if is_selected {
                                    solid_fill(button_bg)
                                } else {
                                    container::Style::default()
                                }
                            }),
                    )
                    .on_press(on_settings(action))
                    ._boxed(),
                );
            }

            // Dedicated compact TTS control block with transport buttons + visual speed bar.
            let ratio = ((tts.speed - 0.5) / 1.5).clamp(0.0, 1.0);
            let filled_steps = (ratio * 100.0).round().clamp(0.0, 100.0) as u16;
            let empty_steps = 100u16.saturating_sub(filled_steps);
            let speed_bar = row![
                container(space::horizontal().height(Length::Fixed(4.0)))
                    .width(Length::FillPortion(filled_steps.max(1)))
                    .height(Length::Fixed(4.0))
                    .style(move |_| solid_fill(value_color))
                    ._boxed(),
                container(space::horizontal().height(Length::Fixed(4.0)))
                    .width(Length::FillPortion(empty_steps.max(1)))
                    .height(Length::Fixed(4.0))
                    .style(move |_| solid_fill(divider_color))
                    ._boxed(),
            ]
            .width(Length::Fill)
            .align_y(Vertical::Center);

            let transport_row = row![
                make_btn("<".to_owned(), "tts_prev", false, false),
                make_btn(tts.state_label.to_owned(), "tts_toggle", true, true),
                make_btn(">".to_owned(), "tts_next", false, false),
            ]
            .spacing(SPACING_XS)
            .width(Length::Fill)
            .align_y(Vertical::Center);

            let speed_row = row![
                make_btn("-".to_owned(), "tts_speed_down", false, false),
                container(speed_bar)
                    .width(Length::Fill)
                    .padding([0.0, SPACING_XS])
                    ._boxed(),
                text(format!("{:.1}x", tts.speed))
                    .font(bold_font)
                    .size(ui.sizes.caption)
                    .color(value_color)
                    .wrapping(text::Wrapping::None)
                    ._boxed(),
                make_btn("+".to_owned(), "tts_speed_up", false, false),
            ]
            .spacing(SPACING_XS)
            .width(Length::Fill)
            .align_y(Vertical::Center);

            col = col.push(
                container(make_divider())
                    .padding([SPACING_XS, 0.0])
                    .width(Length::Fill)
                    ._boxed(),
            );
            col = col.push(make_section_header("TTS"));
            col = col.push(
                container(column![transport_row, speed_row].spacing(SPACING_XS))
                    .padding([SPACING_XS, SPACING_MD])
                    .width(Length::Fill)
                    ._boxed(),
            );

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
            let wrap_cols = (content_w / ui.char_advance(ui.sizes.overlay))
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
                                .size(ui.sizes.chrome)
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
                                    .size(ui.sizes.overlay)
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
                                    .size(ui.sizes.chrome)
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
                                    .size(ui.sizes.chrome)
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
                                .size(ui.sizes.caption)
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
                                    .size(ui.sizes.caption)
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
                                    .size(ui.sizes.overlay)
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
        FloatPayload::TextCard { .. }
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
