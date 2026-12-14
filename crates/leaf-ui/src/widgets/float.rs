use iced::alignment::{Horizontal, Vertical};
use iced::keyboard::Modifiers;
use iced::widget::{column, container, mouse_area, row, shader, space, text};
use iced::{Background, Element, Length, Padding, Rectangle};

use leaf_core::analytics::format_duration_compact;
use leaf_core::float::{
    DictRenderLine, FLOAT_VISIBLE_DICT_LINES, FLOAT_VISIBLE_PIPE_LINES, FloatPayload,
    FloatSurfaceState, build_dict_render_lines,
};
use leaf_core::pane::ShaderMode;
use leaf_core::render::TileId;

use crate::theme::{SPACING_MD, UiTheme, sharp_border, to_iced};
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
    gpu_sync: SharedGpuSync,
    modifiers: Modifiers,
    on_viewport: fn(ViewportInteraction) -> M,
    on_enter: M,
    on_exit: M,
    on_promote: M,
) -> Element<'a, M> {
    let p = &ui.palette;
    let hairline = ui.hairline();
    let font = ui.font();
    let font_bold = ui.font_bold();
    let bg = to_iced(p.base01);
    let border_col = to_iced(p.border_strong);
    let sep_col = to_iced(p.base03);
    let title_col = to_iced(p.base05);
    let body_col = to_iced(p.base05);

    let [fx, fy, fw, fh] = float_state.compute_rect_in_pane(pane_size.0, pane_size.1);
    let header_h = ui.float_header_height();
    let inner_w = (fw - hairline * 2.0).max(40.0);
    let body_h = (fh - header_h - hairline * 2.0).max(40.0);

    let max_header_chars = ((inner_w - SPACING_MD * 2.0).max(40.0)
        / ui.char_advance(ui.sizes.which_key))
    .floor()
    .max(8.0) as usize;
    let header_title = super::truncate_ellipsis(&float_state.title(), max_header_chars);
    let header = container(
        text(header_title)
            .font(font_bold)
            .size(ui.sizes.which_key)
            .color(title_col)
            .wrapping(text::Wrapping::None),
    )
    .width(Length::Fill)
    .height(Length::Fixed(header_h))
    .padding([0.0, SPACING_MD])
    .align_y(Vertical::Center)
    .clip(true);

    let header_div = super::hairline_h(sep_col, hairline);

    let body: Element<'a, M> = match &float_state.payload {
        FloatPayload::PdfLinkPeek { norm_x, norm_y, .. } => {
            // Crop window must match the card rect's aspect in page space,
            // otherwise the texture is stretched. Start from a 36%-height
            // window; widen/narrow it (clamped to the page) to fit.
            let rect_aspect = (inner_w / body_h.max(1.0)).max(0.01);
            let page_aspect = peek_page_aspect.unwrap_or(1.0).max(0.01);
            let mut uv_h = 0.36_f32;
            let mut uv_w = uv_h * rect_aspect / page_aspect;
            if uv_w > 1.0 {
                uv_w = 1.0;
                uv_h = page_aspect / rect_aspect;
            }
            let uv_x = (*norm_x - uv_w * 0.5).clamp(0.0, 1.0 - uv_w);
            let uv_y = (*norm_y - uv_h * 0.5).clamp(0.0, 1.0 - uv_h);
            let frame_rgba = p.page_frame.to_array();
            let program = ViewportProgram {
                pane_id: float_state.pane_id,
                interactive: false,
                is_focused: false,
                over_link: false,
                is_region_select: false,
                void_color: p.base01,
                dark_paper: p.dark_paper,
                dark_ink: p.base05,
                sepia_paper: p.sepia_paper,
                sepia_ink: p.sepia_ink,
                wheel_scroll_px: 48.0,
                wheel_zoom_step: 1.10,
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
                .into()
        }
        FloatPayload::EpubFootnote {
            plain_text,
            scroll_line,
            ..
        } => {
            let lines: Vec<&str> = plain_text.lines().collect();
            let start = (*scroll_line).min(lines.len());
            let end = (start + 14).min(lines.len());
            let visible = if lines.is_empty() {
                plain_text.clone()
            } else {
                lines[start..end].join("\n")
            };
            container(
                text(visible)
                    .font(font)
                    .size(ui.sizes.which_key)
                    .color(body_col),
            )
            .width(Length::Fill)
            .height(Length::Shrink)
            .padding([8.0, SPACING_MD])
            .into()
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
                    .color(body_col),
            )
            .width(Length::Fill)
            .height(Length::Shrink)
            .padding([8.0, SPACING_MD])
            .into()
        }
        FloatPayload::Analytics {
            snapshot,
            selected_idx,
        } => {
            let muted_col = to_iced(p.base04);
            let accent_col = to_iced(p.base0d);
            let track_col = to_iced(p.base02);
            let sel_col = to_iced(p.base06);
            let body_pad_h = 20.0_f32;
            let body_pad_v = 16.0_f32;
            let inner_bar_w = (inner_w - body_pad_h * 2.0).max(40.0);
            let label_w = if inner_bar_w < 320.0 {
                76.0_f32
            } else {
                96.0_f32
            };
            let val_max_chars = ((inner_bar_w - label_w - 8.0).max(40.0)
                / ui.char_advance(ui.sizes.notify_body))
            .floor()
            .max(8.0) as usize;
            let mut content = column![].spacing(14.0).width(Length::Fill);

            let make_metric_row = |label: &'static str, value: String, val_col| {
                let truncated_val = super::truncate_ellipsis(&value, val_max_chars);
                row![
                    container(
                        text(label)
                            .font(font_bold)
                            .size(ui.sizes.float_footer)
                            .color(muted_col)
                            .wrapping(text::Wrapping::None),
                    )
                    .width(Length::Fixed(label_w))
                    .clip(true),
                    container(
                        text(truncated_val)
                            .font(font)
                            .size(ui.sizes.notify_body)
                            .color(val_col)
                            .wrapping(text::Wrapping::None),
                    )
                    .width(Length::Fill)
                    .clip(true),
                ]
                .spacing(8.0)
                .align_y(Vertical::Center)
                .width(Length::Fill)
            };

            if let Some(book) = &snapshot.active_book {
                let mut book_col = column![].spacing(8.0).width(Length::Fill);
                let title_max_chars = (inner_bar_w / ui.char_advance(ui.sizes.which_key + 1.0))
                    .floor()
                    .max(10.0) as usize;
                let book_title = super::truncate_ellipsis(&book.title, title_max_chars);

                book_col = book_col.push(
                    container(
                        text(book_title)
                            .font(font_bold)
                            .size(ui.sizes.which_key + 1.0)
                            .color(sel_col)
                            .wrapping(text::Wrapping::None),
                    )
                    .width(Length::Fill)
                    .clip(true)
                    .padding(Padding {
                        top: 0.0,
                        right: 0.0,
                        bottom: 4.0,
                        left: 0.0,
                    }),
                );

                let cov_val = format!(
                    "{} / {} pages ({:.1}%)",
                    book.covered_pages, book.total_pages, book.coverage_pct
                );
                book_col = book_col.push(make_metric_row("COVERAGE", cov_val, body_col));

                let bar = super::progress_bar_strip(
                    (book.coverage_pct / 100.0).clamp(0.0, 1.0),
                    inner_bar_w,
                    2.0,
                    accent_col,
                    track_col,
                );
                book_col = book_col.push(
                    container(bar)
                        .padding(Padding {
                            top: 2.0,
                            right: 0.0,
                            bottom: 4.0,
                            left: 0.0,
                        })
                        .width(Length::Fill),
                );

                let pace_val = match book.pace_secs {
                    Some(secs) => format!("{} / pg", format_duration_compact(secs.round() as u64)),
                    None => format!("calibrating ({}/5)", book.sample_count.min(5)),
                };
                book_col = book_col.push(make_metric_row("PACE", pace_val, body_col));

                if let Some(book_eta) = &book.book_eta {
                    let eta_val = match &book.chapter_eta {
                        Some(ch_eta) => format!("{ch_eta}   ·   {book_eta}"),
                        None => book_eta.clone(),
                    };
                    book_col = book_col.push(make_metric_row("ETA", eta_val, body_col));
                }

                let focused_val = format!(
                    "{}   ·   {} {}",
                    format_duration_compact(book.focused_secs),
                    book.session_count,
                    if book.session_count == 1 {
                        "session"
                    } else {
                        "sessions"
                    }
                );
                book_col = book_col.push(make_metric_row("FOCUSED", focused_val, muted_col));
                content = content.push(book_col);

                if !book.high_dwell_pages.is_empty() {
                    let mut dwell_col = column![].spacing(6.0).width(Length::Fill);
                    dwell_col = dwell_col.push(
                        container(
                            text("HIGH-DWELL PAGES")
                                .font(font_bold)
                                .size(ui.sizes.float_footer)
                                .color(muted_col)
                                .wrapping(text::Wrapping::None),
                        )
                        .padding(Padding {
                            top: 2.0,
                            right: 0.0,
                            bottom: 2.0,
                            left: 0.0,
                        }),
                    );

                    for (idx, hd) in book.high_dwell_pages.iter().enumerate() {
                        let page_lbl = match &hd.logical_label {
                            Some(log) if log != &hd.physical_1based.to_string() => {
                                format!("p. {} ({log})", hd.physical_1based)
                            }
                            _ => format!("p. {}", hd.physical_1based),
                        };
                        let ch_lbl = hd
                            .chapter
                            .as_deref()
                            .map(|c| format!(" · {c}"))
                            .unwrap_or_default();
                        let left_str = format!("{page_lbl}{ch_lbl}");
                        let right_str = format!(
                            "{}  ({:.1}x)",
                            format_duration_compact(hd.total_secs.round() as u64),
                            hd.multiplier
                        );
                        let is_sel = idx == *selected_idx;
                        let item_col = if is_sel { sel_col } else { body_col };
                        let time_col = if is_sel { accent_col } else { muted_col };
                        let row_el = container(
                            row![
                                container(
                                    text(left_str)
                                        .font(font)
                                        .size(ui.sizes.notify_body)
                                        .color(item_col)
                                        .wrapping(text::Wrapping::None),
                                )
                                .width(Length::Fill)
                                .clip(true),
                                text(right_str)
                                    .font(font)
                                    .size(ui.sizes.notify_body)
                                    .color(time_col)
                                    .wrapping(text::Wrapping::None),
                            ]
                            .spacing(12.0)
                            .align_y(Vertical::Center),
                        )
                        .width(Length::Fill)
                        .padding([6.0, 8.0])
                        .style(move |_| container::Style {
                            background: is_sel.then_some(Background::Color(track_col)),
                            ..Default::default()
                        });
                        dwell_col = dwell_col.push(row_el);
                    }
                    content = content
                        .push(super::hairline_h(sep_col, hairline))
                        .push(dwell_col);
                }
            }

            let g = &snapshot.global;
            let make_stat_pair = |lbl: &'static str, secs: u64, val_col| {
                row![
                    text(lbl)
                        .font(font_bold)
                        .size(ui.sizes.float_footer)
                        .color(muted_col)
                        .wrapping(text::Wrapping::None),
                    text(format_duration_compact(secs))
                        .font(font)
                        .size(ui.sizes.notify_body)
                        .color(val_col)
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(6.0)
                .align_y(Vertical::Center)
            };

            let summary_gap = if inner_bar_w < 340.0 { 10.0 } else { 22.0 };
            let summary_top = container(
                row![
                    make_stat_pair("TODAY", g.today_secs, body_col),
                    make_stat_pair("7D", g.week_secs, body_col),
                    make_stat_pair("30D", g.month_secs, body_col),
                ]
                .spacing(summary_gap)
                .align_y(Vertical::Center),
            )
            .width(Length::Fill)
            .clip(true);

            let summary_fmt = container(
                row![
                    make_stat_pair("PDF", g.pdf_secs, muted_col),
                    make_stat_pair("EPUB", g.epub_secs, muted_col),
                    make_stat_pair("CBZ", g.cbz_secs, muted_col),
                ]
                .spacing(summary_gap)
                .align_y(Vertical::Center),
            )
            .width(Length::Fill)
            .clip(true);

            let summary_col = column![summary_top, summary_fmt]
                .spacing(8.0)
                .width(Length::Fill);

            content = content
                .push(super::hairline_h(sep_col, hairline))
                .push(summary_col);

            container(content)
                .width(Length::Fill)
                .height(Length::Shrink)
                .max_height(body_h)
                .clip(true)
                .padding([body_pad_v, body_pad_h])
                .into()
        }
        FloatPayload::Dictionary {
            result,
            scroll_line,
            active_entry,
            ..
        } => {
            let muted_col = to_iced(p.base04);
            let dim_col = to_iced(p.base03);
            let accent_col = to_iced(p.base0d);
            let head_col = to_iced(p.base06);
            let body_pad_h = 14.0_f32;
            let body_pad_v = 10.0_f32;
            let content_w = (inner_w - body_pad_h * 2.0).max(40.0);
            let wrap_cols = (content_w / ui.char_advance(ui.sizes.which_key))
                .floor()
                .max(20.0) as usize;

            let (lines, _starts) = build_dict_render_lines(result, wrap_cols);
            let max_scroll = lines.len().saturating_sub(FLOAT_VISIBLE_DICT_LINES);
            let start = (*scroll_line).min(max_scroll);
            let end = (start + FLOAT_VISIBLE_DICT_LINES).min(lines.len());

            let footer_text = float_state.footer_text();
            let footer_h = (ui.sizes.float_footer + 10.0).ceil();
            let scroll_area_max_h = (body_h - footer_h - hairline).max(24.0);

            let mut list_col = column![].spacing(3.0).width(Length::Fill);
            for line in &lines[start..end] {
                match line {
                    DictRenderLine::Divider => {
                        let div = container(space::horizontal().height(Length::Fixed(hairline)))
                            .width(Length::Fill)
                            .height(Length::Fixed(hairline))
                            .padding([4.0, 0.0])
                            .style(move |_| container::Style {
                                background: Some(Background::Color(sep_col)),
                                ..Default::default()
                            });
                        list_col = list_col.push(div);
                    }
                    DictRenderLine::EntryHeader {
                        entry_idx,
                        expression,
                        reading,
                        freq_badge,
                    } => {
                        let is_active = *entry_idx == *active_entry;
                        let expr_col = if is_active { accent_col } else { head_col };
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
                                .font(font_bold)
                                .size(ui.sizes.which_key + 3.0)
                                .color(expr_col)
                                .wrapping(text::Wrapping::None),
                        ]
                        .align_y(Vertical::Center)
                        .width(Length::Fill);
                        if !reading_trunc.is_empty() {
                            hrow = hrow.push(
                                text(reading_trunc)
                                    .font(font)
                                    .size(ui.sizes.which_key)
                                    .color(muted_col)
                                    .wrapping(text::Wrapping::None),
                            );
                        }
                        hrow = hrow.push(space::horizontal().width(Length::Fill));
                        if !freq_str.is_empty() {
                            hrow = hrow.push(
                                text(freq_str)
                                    .font(font)
                                    .size(ui.sizes.statusline)
                                    .color(muted_col)
                                    .wrapping(text::Wrapping::None),
                            );
                        }
                        list_col = list_col.push(container(hrow).width(Length::Fill).clip(true));
                    }
                    DictRenderLine::Inflection(reason) => {
                        let inf = super::truncate_ellipsis(reason, wrap_cols);
                        list_col = list_col.push(
                            container(
                                text(inf)
                                    .font(font)
                                    .size(ui.sizes.statusline)
                                    .color(muted_col)
                                    .wrapping(text::Wrapping::None),
                            )
                            .width(Length::Fill)
                            .clip(true),
                        );
                    }
                    DictRenderLine::DictHeader { title, tags } => {
                        let tag_chars = tags.chars().count();
                        let max_title = wrap_cols.saturating_sub(tag_chars + 2).max(8);
                        let t_trunc = super::truncate_ellipsis(title, max_title);
                        let mut drow = row![
                            text(t_trunc)
                                .font(font_bold)
                                .size(ui.sizes.float_footer)
                                .color(muted_col)
                                .wrapping(text::Wrapping::None),
                            space::horizontal().width(Length::Fill),
                        ]
                        .align_y(Vertical::Center)
                        .width(Length::Fill);
                        if !tags.is_empty() {
                            let tags_trunc = super::truncate_ellipsis(tags, wrap_cols / 2);
                            drow = drow.push(
                                text(tags_trunc)
                                    .font(font)
                                    .size(ui.sizes.float_footer)
                                    .color(dim_col)
                                    .wrapping(text::Wrapping::None),
                            );
                        }
                        list_col = list_col.push(
                            container(drow)
                                .width(Length::Fill)
                                .padding([2.0, 0.0])
                                .clip(true),
                        );
                    }
                    DictRenderLine::Gloss(gloss_line) => {
                        list_col = list_col.push(
                            container(
                                text(gloss_line.clone())
                                    .font(font)
                                    .size(ui.sizes.which_key)
                                    .color(body_col)
                                    .wrapping(text::Wrapping::None),
                            )
                            .width(Length::Fill)
                            .clip(true),
                        );
                    }
                }
            }

            let scroll_body = container(list_col)
                .width(Length::Fill)
                .height(Length::Shrink)
                .max_height(scroll_area_max_h)
                .clip(true)
                .padding([body_pad_v, body_pad_h]);

            let footer_div = super::hairline_h(sep_col, hairline);

            let footer_str = super::truncate_ellipsis(&footer_text, wrap_cols.max(24));
            let footer_bar = container(
                text(footer_str)
                    .font(font)
                    .size(ui.sizes.float_footer)
                    .color(muted_col)
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Fill)
            .height(Length::Fixed(footer_h))
            .padding([0.0, body_pad_h])
            .align_y(Vertical::Center)
            .clip(true);

            column![scroll_body, footer_div, footer_bar]
                .width(Length::Fill)
                .height(Length::Shrink)
                .into()
        }
    };

    let card_h = match &float_state.payload {
        FloatPayload::PdfLinkPeek { .. } => Length::Fixed(fh),
        FloatPayload::EpubFootnote { .. }
        | FloatPayload::PipeOutput { .. }
        | FloatPayload::Analytics { .. }
        | FloatPayload::Dictionary { .. } => Length::Shrink,
    };

    let card_col = column![header, header_div, body];

    let card = container(card_col)
        .width(Length::Fixed(fw))
        .height(card_h)
        .max_height(fh)
        .clip(true)
        .style(move |_| container::Style {
            background: Some(Background::Color(bg)),
            border: sharp_border(border_col, hairline),
            ..Default::default()
        });

    let interactive_card = mouse_area(card)
        .on_enter(on_enter)
        .on_exit(on_exit)
        .on_press(on_promote);

    container(interactive_card)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            top: fy.max(0.0),
            right: 0.0,
            bottom: 0.0,
            left: fx.max(0.0),
        })
        .align_x(Horizontal::Left)
        .align_y(Vertical::Top)
        .into()
}
