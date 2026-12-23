use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, mouse_area, row, text};
use iced::{Color, Element, Font, Length};

use super::solid_fill;
use crate::theme::{SPACING_MD, SPACING_SM, UiTheme, to_iced_color};

/// Gap between right-cluster counters; the width math below must
/// use the same value as the row spacing or the budget drifts.
const COUNTER_GAP: f32 = SPACING_MD;

fn status_text<'a, M: 'a>(content: String, font: Font, size: f32, color: Color) -> Element<'a, M> {
    text(content)
        .font(font)
        .size(size)
        .color(color)
        .wrapping(text::Wrapping::None)
        ._boxed()
}

#[derive(Debug, Clone)]
pub struct StatuslineData<'a> {
    pub mode_label: String,
    pub search_counter: Option<String>,
    pub filter_label: Option<String>,
    pub selection_active: bool,
    pub pipe_label: Option<String>,
    pub format_label: Option<&'a str>,
    pub scroll_flags: Vec<&'a str>,
    pub shader_label: Option<&'a str>,
    pub eta_label: Option<String>,
    pub tts_label: Option<String>,
    pub hovered_link: Option<String>,
    pub pending_keys: Option<String>,
    pub zoom_label: String,
    pub physical_page_label: String,
    pub logical_page_label: Option<String>,
}

pub fn statusline<'a, M: Clone + 'a>(
    theme: &UiTheme,
    data: &StatuslineData<'a>,
    window_width: f32,
    on_mode_click: M,
    on_zoom_click: M,
    on_tts_click: M,
    on_session_click: M,
) -> Element<'a, M> {
    let palette = &theme.palette;
    let size = theme.sizes.chrome;
    let hairline = theme.hairline();
    let font = theme.font();
    let bold_font = theme.bold_font();
    let char_advance = theme.char_advance(size);
    let background = to_iced_color(palette.base01);
    let border_color = to_iced_color(palette.base03);

    // 1. Build and measure non-truncatable right-aligned numeric section first.
    // Enforce a narrow-window budget so lower-priority right tokens (search_counter,
    // eta_label) drop cleanly before zoom / page_text ever get clipped on tiny panes.
    let mode_reserve_px = (data.mode_label.chars().count() as f32) * char_advance + 24.0;
    let right_max_px = (window_width - SPACING_MD * 2.0 - mode_reserve_px - 16.0).max(0.0);

    let page_text = {
        let mut page_label = data.physical_page_label.clone();
        if let Some(logical) = &data.logical_page_label
            && !logical.is_empty()
        {
            page_label.push(' ');
            page_label.push_str(logical);
        }
        page_label
    };

    let item_width = |chars: usize, current_gaps: usize| -> f32 {
        (chars as f32) * char_advance + if current_gaps > 0 { COUNTER_GAP } else { 0.0 }
    };

    let mut mandatory_chars = 0usize;
    let mut mandatory_gaps = 0usize;
    if !page_text.is_empty() {
        mandatory_chars += page_text.chars().count();
        mandatory_gaps += 1;
    }
    if !data.zoom_label.is_empty() {
        mandatory_chars += data.zoom_label.chars().count();
        mandatory_gaps += 1;
    }
    if let Some(pending) = &data.pending_keys
        && !pending.is_empty()
    {
        mandatory_chars += pending.chars().count();
        mandatory_gaps += 1;
    }

    let mut used_px = (mandatory_chars as f32) * char_advance
        + (mandatory_gaps.saturating_sub(1) as f32) * COUNTER_GAP;

    // Prioritize search counter (M/N) before TTS, then ETA on narrow panes.
    let mut include_counter = false;
    if let Some(counter) = &data.search_counter
        && !counter.is_empty()
    {
        let extra = item_width(counter.chars().count(), mandatory_gaps);
        if used_px + extra <= right_max_px {
            include_counter = true;
            used_px += extra;
            mandatory_chars += counter.chars().count();
            mandatory_gaps += 1;
        }
    }

    let mut include_tts = false;
    if let Some(tts) = &data.tts_label
        && !tts.is_empty()
    {
        let extra = item_width(tts.chars().count(), mandatory_gaps);
        if used_px + extra <= right_max_px {
            include_tts = true;
            used_px += extra;
            mandatory_chars += tts.chars().count();
            mandatory_gaps += 1;
        }
    }

    let mut include_eta = false;
    if let Some(eta) = &data.eta_label
        && !eta.is_empty()
    {
        let extra = item_width(eta.chars().count(), mandatory_gaps);
        if used_px + extra <= right_max_px {
            include_eta = true;
            used_px += extra;
            mandatory_chars += eta.chars().count();
            mandatory_gaps += 1;
        }
    }
    let _ = used_px;

    let mut right_row = row![].spacing(COUNTER_GAP).align_y(Vertical::Center);
    let right_chars = mandatory_chars;
    let right_gaps = mandatory_gaps;

    let sep_color = to_iced_color(palette.base03);
    let push_sep = |r: iced::widget::Row<Element<'a, M>>, first: &mut bool| {
        if *first {
            *first = false;
            r
        } else {
            r.push(status_text("·".to_owned(), font, size, sep_color))
        }
    };
    let mut is_first_right = true;
    if let Some(pending) = &data.pending_keys
        && !pending.is_empty()
    {
        right_row = push_sep(right_row, &mut is_first_right);
        right_row = right_row.push(status_text(
            pending.clone(),
            font,
            size,
            to_iced_color(palette.base0d),
        ));
    }
    if include_counter && let Some(counter) = &data.search_counter {
        right_row = push_sep(right_row, &mut is_first_right);
        right_row = right_row.push(status_text(
            counter.clone(),
            font,
            size,
            to_iced_color(palette.base0a),
        ));
    }
    if include_tts && let Some(tts) = &data.tts_label {
        right_row = push_sep(right_row, &mut is_first_right);
        right_row = right_row.push(
            mouse_area(status_text(
                tts.clone(),
                font,
                size,
                to_iced_color(palette.base0d),
            ))
            .interaction(iced::mouse::Interaction::Pointer)
            .on_press(on_tts_click.clone())
            ._boxed(),
        );
    }

    if include_eta && let Some(eta) = &data.eta_label {
        right_row = push_sep(right_row, &mut is_first_right);
        let eta_color = if eta.contains("PAUSED") {
            to_iced_color(palette.base0a)
        } else {
            to_iced_color(palette.base04)
        };
        right_row = right_row.push(
            mouse_area(status_text(eta.clone(), font, size, eta_color))
                .interaction(iced::mouse::Interaction::Pointer)
                .on_press(on_session_click.clone())
                ._boxed(),
        );
    }

    if !data.zoom_label.is_empty() {
        right_row = push_sep(right_row, &mut is_first_right);
        right_row = right_row.push(
            mouse_area(status_text(
                data.zoom_label.clone(),
                font,
                size,
                to_iced_color(palette.base04),
            ))
            .interaction(iced::mouse::Interaction::Pointer)
            .on_press(on_zoom_click.clone())
            ._boxed(),
        );
    }

    if !page_text.is_empty() {
        right_row = push_sep(right_row, &mut is_first_right);
        right_row = right_row.push(
            container(status_text(
                page_text,
                font,
                size,
                to_iced_color(palette.base05),
            ))
            .align_x(Horizontal::Right)
            ._boxed(),
        );
    }

    let right_px =
        (right_chars as f32) * char_advance + (right_gaps.saturating_sub(1) as f32) * COUNTER_GAP;
    let left_budget_px = (window_width - SPACING_MD * 2.0 - right_px - 20.0).max(0.0);
    let mut rem_chars = (left_budget_px / char_advance).floor() as usize;

    // 2. Pack left section strictly inside remaining width budget, truncating/dropping
    // secondary flags and hovered links so right-side numeric metrics NEVER overflow.
    let mut left_row = row![].spacing(SPACING_MD).align_y(Vertical::Center);

    let mode_chars = data.mode_label.chars().count();
    rem_chars = rem_chars.saturating_sub(mode_chars + 2);
    left_row = left_row.push(
        mouse_area(status_text(
            data.mode_label.clone(),
            bold_font,
            size,
            to_iced_color(palette.base06),
        ))
        .interaction(iced::mouse::Interaction::Pointer)
        .on_press(on_mode_click.clone())
        ._boxed(),
    );

    if let Some(filter) = &data.filter_label
        && !filter.is_empty()
        && rem_chars >= filter.chars().count()
    {
        rem_chars = rem_chars.saturating_sub(filter.chars().count() + 2);
        left_row = left_row.push(status_text(
            filter.clone(),
            font,
            size,
            to_iced_color(palette.base0d),
        ));
    }

    if let Some(pipe_label) = &data.pipe_label
        && rem_chars >= pipe_label.chars().count()
    {
        rem_chars = rem_chars.saturating_sub(pipe_label.chars().count() + 2);
        left_row = left_row.push(status_text(
            pipe_label.clone(),
            font,
            size,
            to_iced_color(palette.base0a),
        ));
    }

    if data.selection_active && rem_chars >= 3 {
        rem_chars = rem_chars.saturating_sub(5);
        left_row = left_row.push(status_text(
            "SEL".to_owned(),
            font,
            size,
            to_iced_color(palette.base0d),
        ));
    }

    if let Some(format_label) = data.format_label
        && rem_chars >= format_label.chars().count() + 2
    {
        rem_chars = rem_chars.saturating_sub(format_label.chars().count() + 2);
        left_row = left_row.push(status_text(
            format_label.to_owned(),
            font,
            size,
            to_iced_color(palette.base04),
        ));
    }

    if !data.scroll_flags.is_empty() {
        let joined = data.scroll_flags.join(" ");
        let flag_chars = joined.chars().count();
        if rem_chars >= flag_chars + 2 {
            rem_chars = rem_chars.saturating_sub(flag_chars + 2);
            left_row = left_row.push(status_text(
                joined,
                font,
                size,
                to_iced_color(palette.base04),
            ));
        }
    }

    if let Some(shader_label) = data.shader_label
        && rem_chars >= shader_label.chars().count() + 2
    {
        rem_chars = rem_chars.saturating_sub(shader_label.chars().count() + 2);
        left_row = left_row.push(status_text(
            shader_label.to_owned(),
            font,
            size,
            to_iced_color(palette.base04),
        ));
    }

    if let Some(uri) = &data.hovered_link
        && !uri.is_empty()
        && rem_chars >= 8
    {
        let link_str = super::truncate_ellipsis(uri, rem_chars);
        left_row = left_row.push(status_text(
            link_str,
            font,
            size,
            to_iced_color(palette.base0d),
        ));
    }

    let top_rule = super::hairline_h(border_color, hairline);

    let bar_row = row![
        container(left_row).width(Length::Fill).clip(true),
        right_row
    ]
    .width(Length::Fill)
    .spacing(SPACING_SM)
    .align_y(Vertical::Center);

    let bar = container(bar_row)
        .width(Length::Fill)
        .height(Length::Fixed(theme.statusline_height()))
        .padding([0.0, SPACING_MD])
        .align_y(Vertical::Center)
        .style(move |_| solid_fill(background));

    column![top_rule, bar].width(Length::Fill)._boxed()
}
