use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, mouse_area, space, stack, text};
use iced::{Background, Element, Length, Padding};

use leaf_core::NotifySeverity;
use leaf_core::config::ToastPosition;
use leaf_core::notify::ToastItem;

use crate::theme::{SPACING_MD, SPACING_SM, UiTheme, sharp_border, to_iced};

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

    let p = &theme.palette;
    let hairline = theme.hairline();
    let font = theme.font();
    let font_bold = theme.font_bold();
    let bg = to_iced(p.base01);
    let border_col = to_iced(p.border_strong);
    let title_col = to_iced(p.base05);
    let body_col = to_iced(p.base04);

    let (horizontal, vertical, at_bottom) = match position {
        ToastPosition::TopRight => (Horizontal::Right, Vertical::Top, false),
        ToastPosition::TopLeft => (Horizontal::Left, Vertical::Top, false),
        ToastPosition::BottomRight => (Horizontal::Right, Vertical::Bottom, true),
        ToastPosition::BottomLeft => (Horizontal::Left, Vertical::Bottom, true),
    };

    let mut stack_col = column![].spacing(SPACING_SM).align_x(horizontal);

    for item in toasts {
        let strip_col = match item.severity {
            NotifySeverity::Info => to_iced(p.base0d),
            NotifySeverity::Ok => to_iced(p.base0b),
            NotifySeverity::Warn => to_iced(p.base0a),
            NotifySeverity::Error => to_iced(p.base08),
        };

        let mut text_col = column![
            text(item.title.clone())
                .font(font_bold)
                .size(theme.sizes.notify_title)
                .color(title_col)
                .wrapping(text::Wrapping::WordOrGlyph)
                ._boxed()
        ]
        .spacing(2.0);

        if !item.body.is_empty() {
            text_col = text_col.push(
                text(item.body.clone())
                    .font(font)
                    .size(theme.sizes.notify_body)
                    .color(body_col)
                    .wrapping(text::Wrapping::WordOrGlyph)
                    ._boxed(),
            );
        }

        // Flush full-height 3px vertical accent strip along inside-left edge.
        let strip = container(space::horizontal().width(Length::Fixed(3.0)))
            .width(Length::Fixed(3.0))
            .height(Length::Fill)
            .style(move |_| container::Style {
                background: Some(Background::Color(strip_col)),
                ..Default::default()
            });

        let body_box = container(text_col)
            .width(Length::Fixed(340.0))
            .clip(true)
            .padding(Padding {
                top: 8.0,
                right: SPACING_MD,
                bottom: 8.0,
                left: 3.0 + SPACING_MD,
            });

        let card = container(stack![body_box, strip])
            .width(Length::Fixed(340.0))
            .clip(true)
            .style(move |_| container::Style {
                background: Some(Background::Color(bg)),
                border: sharp_border(border_col, hairline),
                ..Default::default()
            });

        let id = item.id;
        stack_col = stack_col.push(mouse_area(card).on_press(on_dismiss(id)));
    }

    // Bottom corners need a Fill-height container for `align_y` to anchor
    // the (oldest-first) column to the bottom edge, growing upward with
    // the newest toast nearest the corner; top corners keep the original
    // Shrink height. The anchored edge clears the header/statusline;
    // the other edges keep the original 12px inset.
    container(stack_col)
        .width(Length::Fill)
        .height(if at_bottom {
            Length::Fill
        } else {
            Length::Shrink
        })
        .padding(Padding {
            top: if at_bottom {
                12.0
            } else {
                theme.header_height() + 12.0
            },
            right: 12.0,
            bottom: if at_bottom {
                theme.statusline_height() + 12.0
            } else {
                12.0
            },
            left: 12.0,
        })
        .align_x(horizontal)
        .align_y(vertical)
        ._boxed()
}
