use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, mouse_area, row, text};
use iced::{Background, Element, Length};

use crate::theme::{SPACING_MD, UiTheme, to_iced};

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
) -> Element<'a, M> {
    let p = &theme.palette;
    let size = theme.sizes.statusline;
    let hairline = theme.hairline();
    let font = theme.font();
    let font_bold = theme.font_bold();
    let adv = theme.char_advance(size);
    let bg = to_iced(p.base01);
    let border_col = to_iced(p.base03);

    // 1. Build and measure non-truncatable right-aligned numeric section first.
    // Enforce a narrow-window budget so lower-priority right tokens (search_counter,
    // eta_label) drop cleanly before zoom / page_str ever get clipped on tiny panes.
    let mode_reserve_px = (data.mode_label.chars().count() as f32) * adv + 24.0;
    let right_max_px = (window_width - SPACING_MD * 2.0 - mode_reserve_px - 16.0).max(0.0);

    let page_str = {
        let mut s = data.physical_page_label.clone();
        if let Some(logical) = &data.logical_page_label
            && !logical.is_empty()
        {
            s.push(' ');
            s.push_str(logical);
        }
        s
    };

    let item_width = |chars: usize, current_gaps: usize| -> f32 {
        (chars as f32) * adv + if current_gaps > 0 { 12.0 } else { 0.0 }
    };

    let mut mandatory_chars = 0usize;
    let mut mandatory_gaps = 0usize;
    if !page_str.is_empty() {
        mandatory_chars += page_str.chars().count();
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

    let mut used_px =
        (mandatory_chars as f32) * adv + (mandatory_gaps.saturating_sub(1) as f32) * 12.0;

    // Search counter lives in the right-hand numeric cluster (with ETA/zoom/
    // pages), not next to the mode label. Included before ETA when it fits.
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

    let mut right_row = row![].spacing(12.0).align_y(Vertical::Center);
    let right_chars = mandatory_chars;
    let right_gaps = mandatory_gaps;

    if let Some(pending) = &data.pending_keys
        && !pending.is_empty()
    {
        right_row = right_row.push(
            text(pending.clone())
                .font(font)
                .size(size)
                .color(to_iced(p.base0d))
                .wrapping(text::Wrapping::None)
                ._boxed(),
        );
    }

    if include_counter && let Some(counter) = &data.search_counter {
        right_row = right_row.push(
            text(counter.clone())
                .font(font)
                .size(size)
                .color(to_iced(p.base0a))
                .wrapping(text::Wrapping::None)
                ._boxed(),
        );
    }

    // Analytics ETA indicator: numeric, right-aligned with the other counters.
    if include_eta && let Some(eta) = &data.eta_label {
        right_row = right_row.push(
            text(eta.clone())
                .font(font)
                .size(size)
                .color(to_iced(p.base04))
                .wrapping(text::Wrapping::None)
                ._boxed(),
        );
    }

    if !data.zoom_label.is_empty() {
        right_row = right_row.push(
            mouse_area(
                text(data.zoom_label.clone())
                    .font(font)
                    .size(size)
                    .color(to_iced(p.base04))
                    .wrapping(text::Wrapping::None),
            )
            .on_press(on_zoom_click.clone())
            ._boxed(),
        );
    }

    if !page_str.is_empty() {
        right_row = right_row.push(
            container(
                text(page_str)
                    .font(font)
                    .size(size)
                    .color(to_iced(p.base05))
                    .wrapping(text::Wrapping::None),
            )
            .align_x(Horizontal::Right)
            ._boxed(),
        );
    }

    let right_px = (right_chars as f32) * adv + (right_gaps.saturating_sub(1) as f32) * 12.0;
    let left_budget_px = (window_width - SPACING_MD * 2.0 - right_px - 20.0).max(0.0);
    let mut rem_chars = (left_budget_px / adv).floor() as usize;

    // 2. Pack left section strictly inside remaining width budget, truncating/dropping
    // secondary flags and hovered links so right-side numeric metrics NEVER overflow.
    let mut left_row = row![].spacing(10.0).align_y(Vertical::Center);

    let mode_chars = data.mode_label.chars().count();
    rem_chars = rem_chars.saturating_sub(mode_chars + 2);
    left_row = left_row.push(
        mouse_area(
            text(data.mode_label.clone())
                .font(font_bold)
                .size(size)
                .color(to_iced(p.base06))
                .wrapping(text::Wrapping::None),
        )
        .on_press(on_mode_click.clone())
        ._boxed(),
    );

    if let Some(filter) = &data.filter_label
        && !filter.is_empty()
        && rem_chars >= filter.chars().count()
    {
        rem_chars = rem_chars.saturating_sub(filter.chars().count() + 2);
        left_row = left_row.push(
            text(filter.clone())
                .font(font)
                .size(size)
                .color(to_iced(p.base0d))
                .wrapping(text::Wrapping::None)
                ._boxed(),
        );
    }

    if let Some(pipe_lbl) = &data.pipe_label
        && rem_chars >= pipe_lbl.chars().count()
    {
        rem_chars = rem_chars.saturating_sub(pipe_lbl.chars().count() + 2);
        left_row = left_row.push(
            text(pipe_lbl.clone())
                .font(font)
                .size(size)
                .color(to_iced(p.base0a))
                .wrapping(text::Wrapping::None)
                ._boxed(),
        );
    }

    if data.selection_active && rem_chars >= 3 {
        rem_chars = rem_chars.saturating_sub(5);
        left_row = left_row.push(
            text("SEL")
                .font(font)
                .size(size)
                .color(to_iced(p.base0d))
                .wrapping(text::Wrapping::None)
                ._boxed(),
        );
    }

    if let Some(fmt) = data.format_label
        && rem_chars >= fmt.chars().count() + 2
    {
        rem_chars = rem_chars.saturating_sub(fmt.chars().count() + 2);
        left_row = left_row.push(
            text(fmt.to_owned())
                .font(font)
                .size(size)
                .color(to_iced(p.base04))
                .wrapping(text::Wrapping::None)
                ._boxed(),
        );
    }

    if !data.scroll_flags.is_empty() {
        let joined = data.scroll_flags.join(" ");
        let n = joined.chars().count();
        if rem_chars >= n + 2 {
            rem_chars = rem_chars.saturating_sub(n + 2);
            left_row = left_row.push(
                text(joined)
                    .font(font)
                    .size(size)
                    .color(to_iced(p.base04))
                    .wrapping(text::Wrapping::None)
                    ._boxed(),
            );
        }
    }

    if let Some(sh) = data.shader_label
        && rem_chars >= sh.chars().count() + 2
    {
        rem_chars = rem_chars.saturating_sub(sh.chars().count() + 2);
        left_row = left_row.push(
            text(sh.to_owned())
                .font(font)
                .size(size)
                .color(to_iced(p.base04))
                .wrapping(text::Wrapping::None)
                ._boxed(),
        );
    }

    if let Some(uri) = &data.hovered_link
        && !uri.is_empty()
        && rem_chars >= 8
    {
        let link_str = super::truncate_ellipsis(uri, rem_chars);
        left_row = left_row.push(
            text(link_str)
                .font(font)
                .size(size)
                .color(to_iced(p.base0d))
                .wrapping(text::Wrapping::None)
                ._boxed(),
        );
    }

    let top_rule = super::hairline_h(border_col, hairline);

    let bar_row = row![
        container(left_row).width(Length::Fill).clip(true),
        right_row
    ]
    .width(Length::Fill)
    .spacing(8.0)
    .align_y(Vertical::Center);

    let bar = container(bar_row)
        .width(Length::Fill)
        .height(Length::Fixed(theme.statusline_height()))
        .padding([0.0, SPACING_MD])
        .align_y(Vertical::Center)
        .style(move |_| container::Style {
            background: Some(Background::Color(bg)),
            ..Default::default()
        });

    column![top_rule, bar].width(Length::Fill)._boxed()
}
