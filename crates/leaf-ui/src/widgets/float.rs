use iced::alignment::{Horizontal, Vertical};
use iced::keyboard::Modifiers;
use iced::widget::{column, container, mouse_area, row, shader, space, text};
use iced::{Background, Element, Length, Padding, Rectangle};

use leaf_core::analytics::format_duration_compact;
use leaf_core::float::{FLOAT_VISIBLE_PIPE_LINES, FloatPayload, FloatSurfaceState};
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
    let footer_col = to_iced(p.base04);

    let [fx, fy, fw, fh] = float_state.compute_rect_in_pane(pane_size.0, pane_size.1);
    let show_footer = matches!(
        float_state.payload,
        FloatPayload::PdfLinkPeek { .. }
            | FloatPayload::EpubFootnote { .. }
            | FloatPayload::PipeOutput { .. }
            | FloatPayload::Analytics { .. }
    );
    let header_h = ui.float_header_height();
    let footer_h = if show_footer {
        ui.float_footer_height()
    } else {
        0.0
    };
    let inner_w = (fw - hairline * 2.0).max(40.0);
    let body_h = (fh - header_h - footer_h - hairline * 3.0).max(40.0);

    let header = container(
        text(float_state.title())
            .font(font_bold)
            .size(ui.sizes.which_key)
            .color(title_col)
            .wrapping(text::Wrapping::None),
    )
    .width(Length::Fill)
    .height(Length::Fixed(header_h))
    .padding([0.0, SPACING_MD])
    .align_y(Vertical::Center);

    let header_div = container(space::horizontal().height(Length::Fixed(hairline)))
        .width(Length::Fill)
        .height(Length::Fixed(hairline))
        .style(move |_| container::Style {
            background: Some(Background::Color(sep_col)),
            ..Default::default()
        });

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
            let inner_bar_w = (inner_w - SPACING_MD * 2.0).max(40.0);
            let mut content = column![].spacing(6.0).width(Length::Fill);

            if let Some(book) = &snapshot.active_book {
                content = content.push(
                    text(book.title.clone())
                        .font(font_bold)
                        .size(ui.sizes.which_key)
                        .color(sel_col)
                        .wrapping(text::Wrapping::None),
                );
                let cov_label = format!(
                    "COVERAGE   {} / {} pages ({:.1}%)",
                    book.covered_pages, book.total_pages, book.coverage_pct
                );
                content = content.push(
                    text(cov_label)
                        .font(font)
                        .size(ui.sizes.notify_body)
                        .color(body_col)
                        .wrapping(text::Wrapping::None),
                );
                let ratio = (book.coverage_pct / 100.0).clamp(0.0, 1.0);
                let fill_w = (inner_bar_w * ratio).round();
                let bar = if fill_w > 0.0 {
                    row![
                        container(space::horizontal().height(Length::Fixed(2.0)))
                            .width(Length::Fixed(fill_w))
                            .height(Length::Fixed(2.0))
                            .style(move |_| container::Style {
                                background: Some(Background::Color(accent_col)),
                                ..Default::default()
                            }),
                        container(space::horizontal().height(Length::Fixed(2.0)))
                            .width(Length::Fill)
                            .height(Length::Fixed(2.0))
                            .style(move |_| container::Style {
                                background: Some(Background::Color(track_col)),
                                ..Default::default()
                            }),
                    ]
                    .width(Length::Fill)
                } else {
                    row![
                        container(space::horizontal().height(Length::Fixed(2.0)))
                            .width(Length::Fill)
                            .height(Length::Fixed(2.0))
                            .style(move |_| container::Style {
                                background: Some(Background::Color(track_col)),
                                ..Default::default()
                            }),
                    ]
                    .width(Length::Fill)
                };
                content = content.push(bar);

                let pace_str = match book.pace_secs {
                    Some(secs) => format!(
                        "PACE       {} / pg",
                        format_duration_compact(secs.round() as u64)
                    ),
                    None => format!("PACE       calibrating ({}/5)", book.sample_count.min(5)),
                };
                content = content.push(
                    text(pace_str)
                        .font(font)
                        .size(ui.sizes.notify_body)
                        .color(body_col)
                        .wrapping(text::Wrapping::None),
                );

                if let Some(book_eta) = &book.book_eta {
                    let eta_str = match &book.chapter_eta {
                        Some(ch_eta) => format!("ETA        {ch_eta} · {book_eta}"),
                        None => format!("ETA        {book_eta}"),
                    };
                    content = content.push(
                        text(eta_str)
                            .font(font)
                            .size(ui.sizes.notify_body)
                            .color(body_col)
                            .wrapping(text::Wrapping::None),
                    );
                }

                let focused_str = format!(
                    "FOCUSED    {} · {} {}",
                    format_duration_compact(book.focused_secs),
                    book.session_count,
                    if book.session_count == 1 {
                        "session"
                    } else {
                        "sessions"
                    }
                );
                content = content.push(
                    text(focused_str)
                        .font(font)
                        .size(ui.sizes.notify_body)
                        .color(muted_col)
                        .wrapping(text::Wrapping::None),
                );

                if !book.high_dwell_pages.is_empty() {
                    let div = container(space::horizontal().height(Length::Fixed(hairline)))
                        .width(Length::Fill)
                        .height(Length::Fixed(hairline))
                        .style(move |_| container::Style {
                            background: Some(Background::Color(sep_col)),
                            ..Default::default()
                        });
                    content = content.push(div).push(
                        text("HIGH-DWELL PAGES")
                            .font(font_bold)
                            .size(ui.sizes.float_footer)
                            .color(muted_col)
                            .wrapping(text::Wrapping::None),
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
                        let line = format!(
                            "{page_lbl}{ch_lbl} · {} ({:.1}x)",
                            format_duration_compact(hd.total_secs.round() as u64),
                            hd.multiplier
                        );
                        let is_sel = idx == *selected_idx;
                        let item_col = if is_sel { sel_col } else { body_col };
                        let row_el = container(
                            text(line)
                                .font(font)
                                .size(ui.sizes.notify_body)
                                .color(item_col)
                                .wrapping(text::Wrapping::None),
                        )
                        .width(Length::Fill)
                        .padding([3.0, 6.0])
                        .style(move |_| container::Style {
                            background: is_sel.then_some(Background::Color(track_col)),
                            ..Default::default()
                        });
                        content = content.push(row_el);
                    }
                }
            }

            let g = &snapshot.global;
            let div = container(space::horizontal().height(Length::Fixed(hairline)))
                .width(Length::Fill)
                .height(Length::Fixed(hairline))
                .style(move |_| container::Style {
                    background: Some(Background::Color(sep_col)),
                    ..Default::default()
                });
            let summary_top = format!(
                "TODAY {} · 7D {} · 30D {}",
                format_duration_compact(g.today_secs),
                format_duration_compact(g.week_secs),
                format_duration_compact(g.month_secs),
            );
            let summary_fmt = format!(
                "PDF {} · EPUB {} · CBZ {}",
                format_duration_compact(g.pdf_secs),
                format_duration_compact(g.epub_secs),
                format_duration_compact(g.cbz_secs),
            );
            content = content
                .push(div)
                .push(
                    text(summary_top)
                        .font(font)
                        .size(ui.sizes.notify_body)
                        .color(body_col)
                        .wrapping(text::Wrapping::None),
                )
                .push(
                    text(summary_fmt)
                        .font(font)
                        .size(ui.sizes.float_footer)
                        .color(muted_col)
                        .wrapping(text::Wrapping::None),
                );

            container(content)
                .width(Length::Fill)
                .height(Length::Shrink)
                .padding([10.0, SPACING_MD])
                .into()
        }
    };

    let card_h = match &float_state.payload {
        FloatPayload::PdfLinkPeek { .. } => Length::Fixed(fh),
        FloatPayload::EpubFootnote { .. }
        | FloatPayload::PipeOutput { .. }
        | FloatPayload::Analytics { .. } => Length::Shrink,
    };

    let mut card_col = column![header, header_div, body];
    if show_footer {
        let footer_div = container(space::horizontal().height(Length::Fixed(hairline)))
            .width(Length::Fill)
            .height(Length::Fixed(hairline))
            .style(move |_| container::Style {
                background: Some(Background::Color(sep_col)),
                ..Default::default()
            });

        let footer = container(
            text(float_state.footer_text())
                .font(font)
                .size(ui.sizes.float_footer)
                .color(footer_col)
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fill)
        .height(Length::Fixed(footer_h))
        .padding([0.0, SPACING_MD])
        .align_y(Vertical::Center);

        card_col = card_col.push(footer_div).push(footer);
    }

    let card = container(card_col)
        .width(Length::Fixed(fw))
        .height(card_h)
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
