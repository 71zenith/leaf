use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, mouse_area, space, stack, text};
use iced::{Element, Length, Padding};

use leaf_core::NotifySeverity;
use leaf_core::config::ToastPosition;
use leaf_core::notify::ToastItem;

use crate::theme::{SPACING_MD, SPACING_SM, UiTheme, to_iced_color};

/// Inset from window edges; the header/statusline edges are
/// cleared by adding the bar height to this inset.
const TOAST_INSET: f32 = SPACING_MD;
use super::{sharp_card_style, solid_fill};

pub fn notification_stack<'a, M: Clone + 'a>(
    theme: &UiTheme,
    toasts: &[ToastItem],
    position: ToastPosition,
    on_dismiss: fn(u64) -> M,
) -> Element<'a, M> {
    if toasts.is_empty() {
        return space::horizontal()
            .width(Length::Shrink)
            .height(Length::Shrink)
            ._boxed();
    }

    let palette = &theme.palette;
    let hairline = theme.hairline();
    let font = theme.font();
    let bold_font = theme.bold_font();
    let background = to_iced_color(palette.base01);
    let border_color = to_iced_color(palette.border_strong);
    let title_color = to_iced_color(palette.base05);
    let body_color = to_iced_color(palette.base04);

    let (horizontal, vertical, at_bottom) = match position {
        ToastPosition::TopRight => (Horizontal::Right, Vertical::Top, false),
        ToastPosition::TopLeft => (Horizontal::Left, Vertical::Top, false),
        ToastPosition::BottomRight => (Horizontal::Right, Vertical::Bottom, true),
        ToastPosition::BottomLeft => (Horizontal::Left, Vertical::Bottom, true),
    };

    let mut stack_column = column![].spacing(SPACING_SM).align_x(horizontal);

    for item in toasts {
        let strip_color = match item.severity {
            NotifySeverity::Info => to_iced_color(palette.base0d),
            NotifySeverity::Ok => to_iced_color(palette.base0b),
            NotifySeverity::Warn => to_iced_color(palette.base0a),
            NotifySeverity::Error => to_iced_color(palette.base08),
        };

        let mut text_column = column![
            text(item.title.clone())
                .font(bold_font)
                .size(theme.sizes.notify_title())
                .color(title_color)
                .wrapping(text::Wrapping::WordOrGlyph)
                ._boxed()
        ]
        .spacing(2.0);

        if !item.body.is_empty() {
            // Cap long toast bodies (e.g. verbose curl/MuPDF errors) so they never dominate the canvas.
            let body = super::truncate_ellipsis(&item.body.replace('\n', " "), 180);
            text_column = text_column.push(
                text(body)
                    .font(font)
                    .size(theme.sizes.caption)
                    .color(body_color)
                    .wrapping(text::Wrapping::WordOrGlyph)
                    ._boxed(),
            );
        }

        let strip = container(space::horizontal().width(Length::Fixed(2.0)))
            .width(Length::Fixed(2.0))
            .height(Length::Fill)
            .style(move |_| solid_fill(strip_color));

        let body_box = container(text_column)
            .width(Length::Fixed(340.0))
            .clip(true)
            .padding(Padding {
                top: SPACING_SM,
                right: SPACING_MD,
                bottom: SPACING_SM,
                left: 2.0 + SPACING_MD,
            });

        let card = container(stack![body_box, strip])
            .width(Length::Fixed(340.0))
            .clip(true)
            .style(move |_| sharp_card_style(background, border_color, hairline));

        let id = item.id;
        stack_column = stack_column.push(mouse_area(card).on_press(on_dismiss(id)));
    }

    // Bottom corners need a Fill-height container for `align_y` to anchor
    // the (oldest-first) column to the bottom edge, growing upward with
    // the newest toast nearest the corner; top corners keep the original
    // Shrink height. The anchored edge clears the header/statusline;
    // the other edges keep the original 12px inset.
    container(stack_column)
        .width(Length::Fill)
        .height(if at_bottom {
            Length::Fill
        } else {
            Length::Shrink
        })
        .padding(Padding {
            top: if at_bottom {
                TOAST_INSET
            } else {
                theme.header_height() + TOAST_INSET
            },
            right: TOAST_INSET,
            bottom: if at_bottom {
                theme.statusline_height() + TOAST_INSET
            } else {
                TOAST_INSET
            },
            left: TOAST_INSET,
        })
        .align_x(horizontal)
        .align_y(vertical)
        ._boxed()
}
