use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, row, space, text};
use iced::{Background, Element, Length};

use leaf_core::keymap::WhichKeyEntry;

use crate::theme::{SPACING_LG, SPACING_MD, SPACING_SM, UiTheme, sharp_border, to_iced};

pub fn which_key_popup<'a, M: 'a>(
    theme: &UiTheme,
    prefix: &[String],
    entries: &[WhichKeyEntry],
    window_width: f32,
) -> Element<'a, M> {
    let p = &theme.palette;
    let hairline = theme.hairline();
    let bg = to_iced(p.base01);
    let border_col = to_iced(p.border_strong);
    let key_col = to_iced(p.base05);
    let label_col = to_iced(p.base04);
    let group_col = to_iced(p.base0d);
    let prefix_col = to_iced(p.base06);
    let size = theme.sizes.which_key;
    let font = theme.font();
    let font_bold = theme.font_bold();
    let adv = theme.char_advance(size);

    let max_key_chars = entries
        .iter()
        .map(|e| e.key.chars().count())
        .max()
        .unwrap_or(3)
        .max(2);
    let max_lbl_chars = entries
        .iter()
        .map(|e| e.label.chars().count())
        .max()
        .unwrap_or(14);

    let key_col_w = ((max_key_chars as f32) * adv + 10.0)
        .ceil()
        .clamp(28.0, 80.0);
    let raw_col_w = (key_col_w + SPACING_SM + (max_lbl_chars as f32) * adv + 18.0)
        .ceil()
        .max(150.0);

    // Allow `which-key` to use wider screen space cleanly rather than clipping items.
    let max_card_w = (window_width - 24.0).max(0.0);
    let inner_avail = (max_card_w - SPACING_LG * 2.0).max(160.0);
    let col_w = raw_col_w.min(inner_avail);
    let max_fit_cols = ((inner_avail + SPACING_MD) / (col_w + SPACING_MD))
        .floor()
        .max(1.0) as usize;
    let num_cols = entries.len().clamp(1, 5).min(max_fit_cols);
    let rows_per_col = entries.len().div_ceil(num_cols).max(1);
    let max_lbl_fit = ((col_w - key_col_w - SPACING_SM - 4.0).max(40.0) / adv)
        .floor()
        .max(6.0) as usize;

    let mut cols_row = row![].spacing(SPACING_MD).align_y(Vertical::Top);
    for col_idx in 0..num_cols {
        let start = col_idx * rows_per_col;
        if start >= entries.len() {
            break;
        }
        let end = (start + rows_per_col).min(entries.len());
        let mut col_stack = column![].spacing(4.0).width(Length::Fixed(col_w));
        for entry in &entries[start..end] {
            let lbl_color = if entry.is_group { group_col } else { label_col };
            let lbl_text = truncate_ellipsis(&entry.label, max_lbl_fit);
            let item_row = row![
                container(
                    text(entry.key.clone())
                        .font(font_bold)
                        .size(size)
                        .color(key_col)
                        .wrapping(text::Wrapping::None)
                )
                .width(Length::Fixed(key_col_w)),
                text(lbl_text)
                    .font(font)
                    .size(size)
                    .color(lbl_color)
                    .wrapping(text::Wrapping::None),
            ]
            .width(Length::Fixed(col_w))
            .spacing(SPACING_SM)
            .align_y(Vertical::Center);
            col_stack = col_stack.push(item_row);
        }
        cols_row = cols_row.push(col_stack);
    }

    let prefix_header = text(format!("{} -", prefix.join(" ")))
        .font(font_bold)
        .size(size)
        .color(prefix_col)
        .wrapping(text::Wrapping::None);

    let card_content = column![prefix_header, cols_row]
        .spacing(SPACING_SM)
        .padding([8.0, SPACING_LG]);

    let card = container(card_content)
        .max_width(max_card_w)
        .style(move |_| container::Style {
            background: Some(Background::Color(bg)),
            border: sharp_border(border_col, hairline),
            ..Default::default()
        });

    container(
        column![
            space::vertical().height(Length::Fill),
            card,
            space::vertical().height(Length::Fixed(theme.statusline_height() + 10.0)),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Horizontal::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn truncate_ellipsis(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    if max_chars <= 1 {
        return "…".to_owned();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}
