use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, row, space, text};
use iced::{Element, Length};

use leaf_core::keymap::WhichKeyEntry;

use super::sharp_card_style;
use crate::theme::{SPACING_LG, SPACING_MD, SPACING_SM, SPACING_XS, UiTheme, to_iced_color};

pub fn which_key_popup<'a, M: Clone + 'a>(
    theme: &UiTheme,
    prefix: &[String],
    entries: &[WhichKeyEntry],
    window_width: f32,
) -> Element<'a, M> {
    let palette = &theme.palette;
    let hairline = theme.hairline();
    let background = to_iced_color(palette.base01);
    let border_color = to_iced_color(palette.border_strong);
    let key_color = to_iced_color(palette.base05);
    let plain_label_color = to_iced_color(palette.base04);
    let group_color = to_iced_color(palette.base0d);
    let prefix_color = to_iced_color(palette.base06);
    let size = theme.sizes.overlay;
    let font = theme.font();
    let bold_font = theme.bold_font();
    let char_advance = theme.char_advance(size);

    let max_key_chars = entries
        .iter()
        .map(|e| e.key.chars().count())
        .max()
        .unwrap_or(3)
        .max(2);
    let max_label_chars = entries
        .iter()
        .map(|e| e.label.chars().count())
        .max()
        .unwrap_or(14);

    let key_col_w = ((max_key_chars as f32) * char_advance + 10.0)
        .ceil()
        .clamp(28.0, 80.0);
    let raw_col_w = (key_col_w + SPACING_SM + (max_label_chars as f32) * char_advance + 18.0)
        .ceil()
        .max(150.0);

    // Allow `which-key` to use wider screen space cleanly rather than clipping items.
    let max_card_w = (window_width - 24.0).max(0.0);
    let inner_avail = (max_card_w - SPACING_LG * 2.0).max(160.0);
    let col_w = raw_col_w.min(inner_avail);
    let max_fit_cols = ((inner_avail + SPACING_MD) / (col_w + SPACING_MD))
        .floor()
        .max(1.0) as usize;
    // Balance entries into up to 3 columns so larger leader menus stay compact
    // and readable without spilling vertically.
    const MAX_ROWS_PER_COL: usize = 4;
    let num_cols = entries
        .len()
        .div_ceil(MAX_ROWS_PER_COL)
        .clamp(1, 3)
        .min(max_fit_cols);
    let rows_per_column = entries.len().div_ceil(num_cols).max(1);
    let max_label_fit_chars = ((col_w - key_col_w - SPACING_SM - 4.0).max(40.0) / char_advance)
        .floor()
        .max(6.0) as usize;

    // Put +groups before leaf bindings so large menus like `SPC` and `SPC t` scan cleanly.
    let mut sorted_entries: Vec<&WhichKeyEntry> = entries.iter().collect();
    sorted_entries.sort_by_key(|e| (!e.is_group, e.key.as_str()));

    let mut cols_row = row![].spacing(SPACING_MD).align_y(Vertical::Top);
    for col_idx in 0..num_cols {
        let start = col_idx * rows_per_column;
        if start >= sorted_entries.len() {
            break;
        }
        let end = (start + rows_per_column).min(sorted_entries.len());
        let mut col_stack = column![].spacing(SPACING_XS).width(Length::Fixed(col_w));
        for entry in &sorted_entries[start..end] {
            let label_color = if entry.is_group {
                group_color
            } else {
                plain_label_color
            };
            let label_text = super::truncate_ellipsis(&entry.label, max_label_fit_chars);
            let item_row = row![
                container(
                    text(entry.key.clone())
                        .font(bold_font)
                        .size(size)
                        .color(key_color)
                        .wrapping(text::Wrapping::None)
                )
                .width(Length::Fixed(key_col_w)),
                text(label_text)
                    .font(font)
                    .size(size)
                    .color(label_color)
                    .wrapping(text::Wrapping::None),
            ]
            .width(Length::Fixed(col_w))
            .spacing(SPACING_SM)
            .align_y(Vertical::Center);
            col_stack = col_stack.push(item_row);
        }
        cols_row = cols_row.push(col_stack);
    }

    let prefix_str = prefix.join(" ");
    let group_hint = match prefix_str.as_str() {
        "SPC" => Some("leader"),
        "SPC a" => Some("TTS"),
        "SPC e" => Some("session"),
        "SPC f" => Some("file"),
        "SPC h" => Some("highlights"),
        "SPC o" => Some("OCR"),
        "SPC s" => Some("search"),
        "SPC t" => Some("toggles"),
        "SPC u" => Some("UI"),
        "SPC w" => Some("windows"),
        _ => None,
    };
    let header_label = match group_hint {
        Some(hint) => format!("{prefix_str} · {hint}"),
        None => prefix_str,
    };
    let prefix_header = text(header_label)
        .font(bold_font)
        .size(size)
        .color(prefix_color)
        .wrapping(text::Wrapping::None);

    let cols_total_w = num_cols as f32 * col_w + (num_cols.saturating_sub(1) as f32) * SPACING_MD;
    let divider_color = to_iced_color(palette.base03);
    let divider = container(space::horizontal().height(Length::Fixed(hairline)))
        .width(Length::Fixed(cols_total_w))
        .height(Length::Fixed(hairline))
        .style(move |_| super::solid_fill(divider_color));
    let card_content = column![prefix_header, divider, cols_row]
        .spacing(SPACING_SM)
        .padding([SPACING_SM, SPACING_LG]);

    let card = container(card_content)
        .clip(true)
        .style(move |_| sharp_card_style(background, border_color, hairline));

    container(
        column![
            space::vertical().height(Length::Fill),
            card,
            space::vertical().height(Length::Fixed(theme.statusline_height() + SPACING_MD)),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Horizontal::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    ._boxed()
}
