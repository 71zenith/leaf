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

use super::{h_fill, label, maybe_solid_fill, sharp_card_style, solid_fill};
use crate::theme::{SPACING_LG, SPACING_MD, SPACING_SM, SPACING_XS, UiTheme, to_iced_color};
use crate::viewport::{
    DrawPageQuad, DrawSolidRect, SharedGpuSync, ViewportInteraction, ViewportProgram,
};

/// Page-peek rendering and input-tuning inputs for the float's embedded viewport.
pub struct FloatViewport {
    pub peek_tile_id: Option<TileId>,
    pub peek_page_aspect: Option<f32>,
    pub pane_shader: ShaderMode,
    pub wheel_scroll_px: f32,
    pub wheel_zoom_step: f32,
    pub gpu_sync: SharedGpuSync,
    pub modifiers: Modifiers,
}

pub struct FloatMessages<M> {
    pub on_viewport: fn(ViewportInteraction) -> M,
    pub on_enter: M,
    pub on_exit: M,
    pub on_promote: M,
    pub on_settings: fn(&'static str) -> M,
    pub on_dict_entry: fn(usize) -> M,
    pub on_tts_bar: fn(bool, f32) -> M,
}

pub fn floating_surface_card<'a, M: Clone + 'static>(
    ui: &UiTheme,
    float_state: &FloatSurfaceState,
    pane_size: (f32, f32),
    viewport: FloatViewport,
    messages: FloatMessages<M>,
) -> Element<'a, M> {
    let FloatViewport {
        peek_tile_id,
        peek_page_aspect,
        pane_shader,
        wheel_scroll_px,
        wheel_zoom_step,
        gpu_sync,
        modifiers,
    } = viewport;
    let FloatMessages {
        on_viewport,
        on_enter,
        on_exit,
        on_promote,
        on_settings,
        on_dict_entry,
        on_tts_bar,
    } = messages;
    let palette = &ui.palette;
    let hairline = ui.hairline();
    let font = ui.font();
    let background = to_iced_color(palette.base01);
    let border_color = to_iced_color(palette.border_strong);
    let sep_color = to_iced_color(palette.base03);
    let body_color = to_iced_color(palette.base05);

    let [float_x, float_y, float_w, float_h] =
        float_state.compute_rect_in_pane(pane_size.0, pane_size.1);
    let header_h = ui.float_header_height();
    let inner_w = (float_w - hairline * 2.0).max(40.0);
    let body_h = (float_h - header_h - hairline * 2.0).max(40.0);

    let header = super::surface_header(
        ui,
        &float_state.title(),
        header_h,
        SPACING_MD,
        None,
        inner_w,
    );

    let header_div = super::hairline_h(sep_color, hairline);

    let body: Element<'a, M> = match &float_state.payload {
        FloatPayload::PdfLinkPeek {
            norm_x,
            norm_y,
            zoom_h,
            ..
        } => {
            // Crop window must match the card rect's aspect in page space or the texture stretches.
            let rect_aspect = (inner_w / body_h.max(1.0)).max(0.01);
            let page_aspect = peek_page_aspect.unwrap_or(1.0).max(0.01);
            let mut uv_h = (*zoom_h).clamp(0.08, 0.65);
            let mut uv_w = uv_h * rect_aspect / page_aspect;
            if uv_w > 1.0 {
                uv_w = 1.0;
                uv_h = page_aspect / rect_aspect;
            }
            let uv_x = (*norm_x - uv_w * 0.5).clamp(0.0, 1.0 - uv_w);
            let uv_y = (*norm_y - uv_h * 0.5).clamp(0.0, 1.0 - uv_h);
            let frame_rgba = palette.page_frame.to_array();
            let mut program = ViewportProgram::from_palette(
                float_state.pane_id,
                palette,
                palette.base01,
                gpu_sync,
                modifiers,
                on_viewport,
            );
            program.wheel_scroll_px = wheel_scroll_px;
            program.wheel_zoom_step = wheel_zoom_step;
            program.pages = vec![DrawPageQuad {
                tile_id: peek_tile_id,
                rect: Rectangle {
                    x: 0.0,
                    y: 0.0,
                    width: inner_w,
                    height: body_h,
                },
                uv_rect: [uv_x, uv_y, uv_w, uv_h],
                shader_mode: pane_shader,
            }];
            program.frame_rects = vec![DrawSolidRect {
                rect: Rectangle {
                    x: 0.0,
                    y: 0.0,
                    width: inner_w,
                    height: body_h,
                },
                color: frame_rgba,
                border_color: None,
            }];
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
            let (start, end) = super::scroll_window(*scroll_line, *visible_lines, lines.len());
            let visible = if lines.is_empty() {
                if jump_target.is_some() {
                    full_text.clone()
                } else {
                    "(empty output)".to_owned()
                }
            } else {
                lines[start..end].join("\n")
            };
            let content = container(
                text(visible)
                    .font(font)
                    .size(ui.sizes.overlay)
                    .color(body_color),
            )
            .width(Length::Fill)
            .height(Length::Shrink)
            .padding([SPACING_SM, SPACING_MD])
            ._boxed();
            super::with_scroll_hairline(
                content,
                *scroll_line,
                *visible_lines,
                lines.len(),
                Length::Fill,
                to_iced_color(palette.base02),
                to_iced_color(palette.base04),
            )
        }
        FloatPayload::SettingsMenu {
            selected,
            rows,
            tts,
        } => float_settings_body(
            ui,
            pane_size.1,
            *selected,
            rows,
            tts,
            on_settings,
            on_tts_bar,
        ),
        FloatPayload::StatsCard {
            sections,
            scroll_line,
            session_active,
            session_paused,
            ..
        } => float_stats_body(
            ui,
            sections,
            *scroll_line,
            *session_active,
            *session_paused,
            on_settings,
        ),
        FloatPayload::Dictionary {
            result,
            scroll_line,
            active_entry,
            ..
        } => float_dict_body(
            ui,
            inner_w,
            result,
            *scroll_line,
            *active_entry,
            on_dict_entry,
        ),
    };

    let card_h = match &float_state.payload {
        FloatPayload::PdfLinkPeek { .. } => Length::Fixed(float_h),
        FloatPayload::TextCard { .. }
        | FloatPayload::Dictionary { .. }
        | FloatPayload::SettingsMenu { .. }
        | FloatPayload::StatsCard { .. } => Length::Shrink,
    };

    let card_column = column![header, header_div, body];

    let card = container(card_column)
        .width(Length::Fixed(float_w))
        .height(card_h)
        .padding(hairline)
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

fn make_card_btn<'a, M: Clone + 'static>(
    ui: &UiTheme,
    lbl: String,
    action: &'static str,
    accent: bool,
    fill: bool,
    on_settings: fn(&'static str) -> M,
) -> Element<'a, M> {
    let palette = &ui.palette;
    let sep_color = to_iced_color(palette.base03);
    let value_color = to_iced_color(palette.base0d);
    let button_bg = ui.selection_bg();
    let selected_color = to_iced_color(palette.base06);
    let hairline = ui.hairline();
    let fg = if accent { value_color } else { selected_color };
    let btn_container = container(label(lbl, ui.bold_font(), ui.sizes.caption, fg))
        .padding([SPACING_XS, SPACING_SM])
        .align_x(Horizontal::Center)
        .width(if fill { Length::Fill } else { Length::Shrink })
        .style(move |_| sharp_card_style(button_bg, sep_color, hairline));
    mouse_area(btn_container)
        .on_press(on_settings(action))
        ._boxed()
}

fn float_settings_body<'a, M: Clone + 'static>(
    ui: &UiTheme,
    pane_h: f32,
    selected: usize,
    rows: &[leaf_core::float::SettingsMenuRow],
    tts: &leaf_core::float::SettingsTtsControls,
    on_settings: fn(&'static str) -> M,
    on_tts_bar: fn(bool, f32) -> M,
) -> Element<'a, M> {
    let palette = &ui.palette;
    let font = ui.font();
    let bold_font = ui.bold_font();
    let make_btn = |lbl: String, action: &'static str, accent: bool, fill: bool| {
        make_card_btn(ui, lbl, action, accent, fill, on_settings)
    };
    let label_color = to_iced_color(palette.base04);
    let value_color = to_iced_color(palette.base0d);
    let divider_color = to_iced_color(palette.base03);
    let button_bg = ui.selection_bg();
    // Selected row uses emphasis (base06), not the blue reserved for values/links.
    let selected_color = to_iced_color(palette.base06);
    let hairline = ui.hairline();
    let mut col = column![].spacing(1.0).width(Length::Fill);

    // Window rows around `selected` so short panes/splits never clip the active row.
    let est_row_h = (ui.sizes.overlay * 1.9).max(20.0);
    let max_visible_rows =
        (((pane_h - 240.0) / est_row_h).floor() as usize).clamp(4, rows.len().max(4));
    let win_start = if selected < rows.len() && rows.len() > max_visible_rows {
        (selected + 1)
            .saturating_sub(max_visible_rows)
            .min(rows.len().saturating_sub(max_visible_rows))
    } else {
        rows.len().saturating_sub(max_visible_rows)
    };
    let win_end = (win_start + max_visible_rows).min(rows.len());

    for (row_idx, item) in rows.iter().enumerate().take(win_end).skip(win_start) {
        if let Some(sec) = item.section {
            if row_idx > 0 {
                col = col.push(
                    container(super::hairline_h(divider_color, hairline))
                        .padding([SPACING_XS, 0.0])
                        .width(Length::Fill)
                        ._boxed(),
                );
            }
            col = col.push(super::section_label(ui, sec, label_color, SPACING_MD));
        }
        let is_selected = row_idx == selected;
        let row_label_color = if is_selected {
            selected_color
        } else {
            label_color
        };
        let r = row![
            container(label(item.label, font, ui.sizes.overlay, row_label_color))
                .width(Length::Fill)
                .clip(true)
                ._boxed(),
            label(item.value.clone(), bold_font, ui.sizes.overlay, value_color),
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
                    .style(move |_| maybe_solid_fill(is_selected, button_bg)),
            )
            .on_press(on_settings(item.action))
            ._boxed(),
        );
    }

    let ratio = ((tts.speed - 0.5) / 1.5).clamp(0.0, 1.0);
    let vol_ratio = (tts.volume / 2.0).clamp(0.0, 1.0);
    let tts_transport_selected = selected == rows.len();
    let tts_speed_selected = selected == rows.len() + 1;
    let tts_volume_selected = selected == rows.len() + 2;
    let make_click_bar = |frac: f32, is_speed: bool| -> Element<'a, M> {
        const SEGS: usize = 16;
        let mut bar = row![]
            .width(Length::Fill)
            .height(Length::Fixed(10.0))
            .align_y(Vertical::Center);
        for i in 0..SEGS {
            let target_frac = (i + 1) as f32 / SEGS as f32;
            let target_val = if is_speed {
                0.5 + target_frac * 1.5
            } else {
                target_frac * 2.0
            };
            bar = bar.push(
                mouse_area(
                    container(space::horizontal().height(Length::Fixed(4.0)))
                        .width(Length::Fill)
                        .height(Length::Fixed(10.0))
                        .align_y(Vertical::Center)
                        .style(move |_| container::Style::default()),
                )
                .interaction(iced::mouse::Interaction::Pointer)
                .on_press(on_tts_bar(is_speed, target_val))
                ._boxed(),
            );
        }
        // Visual overlay bar underneath so it renders as one continuous hairline bar.
        let f = (frac * 100.0).round().clamp(0.0, 100.0) as u16;
        let e = 100u16.saturating_sub(f);
        let visual = row![
            container(space::horizontal().height(Length::Fixed(4.0)))
                .width(Length::FillPortion(f.max(1)))
                .height(Length::Fixed(4.0))
                .style(move |_| solid_fill(value_color))
                ._boxed(),
            container(space::horizontal().height(Length::Fixed(4.0)))
                .width(Length::FillPortion(e.max(1)))
                .height(Length::Fixed(4.0))
                .style(move |_| solid_fill(divider_color))
                ._boxed(),
        ]
        .width(Length::Fill)
        .height(Length::Fixed(10.0))
        .align_y(Vertical::Center);
        iced::widget::stack![visual, bar]
            .width(Length::Fill)
            ._boxed()
    };
    let speed_bar = make_click_bar(ratio, true);
    let volume_bar = make_click_bar(vol_ratio, false);

    let transport_row = row![
        make_btn("<".to_owned(), "tts_prev", false, false),
        make_btn(tts.state_label.to_owned(), "tts_toggle", true, true),
        make_btn(">".to_owned(), "tts_next", false, false),
        make_btn("STOP".to_owned(), "tts_stop", false, false),
        make_btn("VOICE".to_owned(), "tts_voice", false, false),
    ]
    .spacing(SPACING_XS)
    .width(Length::Fill)
    .align_y(Vertical::Center);

    let make_slider_row = |bar: Element<'a, M>,
                           readout: String,
                           down_action: &'static str,
                           up_action: &'static str| {
        row![
            make_btn("-".to_owned(), down_action, false, false),
            container(bar)
                .width(Length::Fill)
                .padding([0.0, SPACING_XS])
                ._boxed(),
            text(readout)
                .font(bold_font)
                .size(ui.sizes.caption)
                .color(value_color)
                .wrapping(text::Wrapping::None)
                ._boxed(),
            make_btn("+".to_owned(), up_action, false, false),
        ]
        .spacing(SPACING_XS)
        .width(Length::Fill)
        .align_y(Vertical::Center)
    };

    let speed_row = make_slider_row(
        speed_bar,
        format!("{:.1}x", tts.speed),
        "tts_speed_down",
        "tts_speed_up",
    );

    let volume_row = make_slider_row(
        volume_bar,
        format!("{}%", (tts.volume * 100.0).round() as i32),
        "tts_volume_down",
        "tts_volume_up",
    );

    col = col.push(
        container(super::hairline_h(divider_color, hairline))
            .padding([SPACING_XS, 0.0])
            .width(Length::Fill)
            ._boxed(),
    );
    col = col.push(super::section_label(ui, "TTS", label_color, SPACING_MD));
    let mut tts_col = column![
        container(transport_row)
            .style(move |_| maybe_solid_fill(tts_transport_selected, button_bg)),
        container(speed_row).style(move |_| maybe_solid_fill(tts_speed_selected, button_bg)),
        container(volume_row).style(move |_| maybe_solid_fill(tts_volume_selected, button_bg)),
    ]
    .spacing(SPACING_XS);
    if !tts.model_ready {
        tts_col = tts_col.push(make_btn(
            "DOWNLOAD MODEL".to_owned(),
            "tts_download",
            true,
            true,
        ));
    }
    col = col.push(
        container(tts_col)
            .padding([SPACING_XS, SPACING_MD])
            .width(Length::Fill)
            ._boxed(),
    );

    container(col).padding([SPACING_SM, 0.0])._boxed()
}

fn float_stats_body<'a, M: Clone + 'static>(
    ui: &UiTheme,
    sections: &[leaf_core::float::StatsSection],
    scroll_line: usize,
    session_active: bool,
    session_paused: bool,
    on_settings: fn(&'static str) -> M,
) -> Element<'a, M> {
    let palette = &ui.palette;
    let font = ui.font();
    let bold_font = ui.bold_font();
    let label_color = to_iced_color(palette.base04);
    let value_color = to_iced_color(palette.base0d);
    let divider_color = to_iced_color(palette.base03);
    let hairline = ui.hairline();
    let make_btn = |lbl: &'static str, action: &'static str, accent: bool| {
        make_card_btn(ui, lbl.to_owned(), action, accent, true, on_settings)
    };

    let mut flat_lines: Vec<(bool, Option<&str>, &str, &str)> = Vec::new();
    for (idx, sec) in sections.iter().enumerate() {
        flat_lines.push((idx > 0, Some(sec.title), "", ""));
        for (k, v) in &sec.rows {
            flat_lines.push((false, None, k.as_str(), v.as_str()));
        }
    }
    const VISIBLE: usize = 12;
    let (start, end) = super::scroll_window(scroll_line, VISIBLE, flat_lines.len());

    let mut col = column![].spacing(SPACING_XS).width(Length::Fill);
    for (div_before, header_opt, k, v) in &flat_lines[start..end] {
        if *div_before {
            col = col.push(super::hairline_h(divider_color, hairline));
        }
        if let Some(title) = header_opt {
            col = col.push(super::section_label(ui, title, label_color, SPACING_MD));
        } else {
            let r = row![
                container(label(*k, font, ui.sizes.overlay, label_color))
                    .width(Length::Fill)
                    ._boxed(),
                label(*v, bold_font, ui.sizes.overlay, value_color),
            ]
            .spacing(SPACING_MD)
            .align_y(Vertical::Center)
            .width(Length::Fill);
            col = col.push(
                container(r)
                    .padding([1.0, SPACING_MD])
                    .width(Length::Fill)
                    ._boxed(),
            );
        }
    }
    col = col.push(super::hairline_h(divider_color, hairline));
    let actions = if session_active {
        row![
            make_btn(
                if session_paused { "RESUME" } else { "PAUSE" },
                "session_pause",
                true
            ),
            make_btn("STOP", "session_stop", false),
        ]
    } else {
        row![
            make_btn("START 25m", "session_start_25", true),
            make_btn("START 50m", "session_start_50", false),
        ]
    }
    .spacing(SPACING_XS)
    .width(Length::Fill);
    col = col.push(
        container(actions)
            .padding([SPACING_XS, SPACING_MD])
            .width(Length::Fill)
            ._boxed(),
    );
    let card = container(col).padding([SPACING_SM, 0.0])._boxed();
    super::with_scroll_hairline(
        card,
        scroll_line,
        VISIBLE,
        flat_lines.len(),
        Length::Fill,
        to_iced_color(palette.base02),
        to_iced_color(palette.base04),
    )
}

fn float_dict_body<'a, M: Clone + 'static>(
    ui: &UiTheme,
    inner_w: f32,
    result: &leaf_core::dict::LookupResult,
    scroll_line: usize,
    active_entry: usize,
    on_dict_entry: fn(usize) -> M,
) -> Element<'a, M> {
    let palette = &ui.palette;
    let font = ui.font();
    let bold_font = ui.bold_font();
    let hairline = ui.hairline();
    let sep_color = to_iced_color(palette.base03);
    let body_color = to_iced_color(palette.base05);
    let muted_color = to_iced_color(palette.base04);
    let accent_color = to_iced_color(palette.base0d);
    let heading_color = to_iced_color(palette.base06);
    let content_w = (inner_w - SPACING_LG * 2.0).max(40.0);
    let wrap_cols = (content_w / ui.char_advance(ui.sizes.overlay))
        .floor()
        .max(20.0) as usize;

    let (lines, _starts) = build_dict_render_lines(result, wrap_cols);
    let (start, end) = super::scroll_window(scroll_line, FLOAT_VISIBLE_DICT_LINES, lines.len());

    let mut list_column = column![].spacing(SPACING_XS).width(Length::Fill);
    for line in &lines[start..end] {
        match line {
            DictRenderLine::Divider => {
                list_column = list_column.push(
                    container(super::hairline_h(sep_color, hairline))
                        .padding([SPACING_XS, 0.0])
                        .width(Length::Fill)
                        ._boxed(),
                );
            }
            DictRenderLine::EntryHeader {
                entry_idx,
                expression,
                reading,
                freq_badge,
            } => {
                let expr_color = if *entry_idx == active_entry {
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
                    0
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

                let mut hrow = row![label(expr_trunc, bold_font, ui.sizes.chrome, expr_color)]
                    .align_y(Vertical::Center)
                    .width(Length::Fill);
                if !reading_trunc.is_empty() {
                    hrow = hrow.push(label(reading_trunc, font, ui.sizes.overlay, muted_color));
                }
                hrow = hrow.push(h_fill());
                if !freq_str.is_empty() {
                    hrow = hrow.push(label(freq_str, font, ui.sizes.chrome, muted_color));
                }
                list_column = list_column.push(
                    mouse_area(container(hrow).width(Length::Fill).clip(true))
                        .on_press(on_dict_entry(*entry_idx))
                        ._boxed(),
                );
            }
            DictRenderLine::Inflection(reason) => {
                list_column = list_column.push(
                    container(label(
                        super::truncate_ellipsis(reason, wrap_cols),
                        font,
                        ui.sizes.chrome,
                        muted_color,
                    ))
                    .width(Length::Fill)
                    .clip(true)
                    ._boxed(),
                );
            }
            DictRenderLine::DictHeader { title, tags } => {
                let max_title = wrap_cols.saturating_sub(tags.chars().count() + 2).max(8);
                let mut drow = row![
                    label(
                        super::truncate_ellipsis(title, max_title),
                        bold_font,
                        ui.sizes.caption,
                        muted_color,
                    ),
                    h_fill(),
                ]
                .align_y(Vertical::Center)
                .width(Length::Fill);
                if !tags.is_empty() {
                    drow = drow.push(label(
                        super::truncate_ellipsis(tags, wrap_cols / 2),
                        font,
                        ui.sizes.caption,
                        muted_color,
                    ));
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
                    container(label(
                        gloss_line.clone(),
                        font,
                        ui.sizes.overlay,
                        body_color,
                    ))
                    .width(Length::Fill)
                    .clip(true)
                    ._boxed(),
                );
            }
        }
    }

    let content = container(list_column)
        .width(Length::Fill)
        .height(Length::Shrink)
        .clip(true)
        .padding([SPACING_MD, SPACING_LG])
        ._boxed();
    super::with_scroll_hairline(
        content,
        scroll_line,
        FLOAT_VISIBLE_DICT_LINES,
        lines.len(),
        Length::Fill,
        to_iced_color(palette.base02),
        to_iced_color(palette.base04),
    )
}
