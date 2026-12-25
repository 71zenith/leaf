use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{self, Tree, Widget};
use iced::advanced::{Renderer as _, Shell, renderer};
use iced::alignment::{Horizontal, Vertical};
use iced::mouse;
use iced::widget::{container, row, space, text};
use iced::{Background, Color, Element, Event, Length, Rectangle, Size};

use crate::theme::{SPACING_MD, SPACING_XS, UiTheme, sharp_border, to_iced_color};

pub mod float;
pub mod header;
pub mod library;
pub mod notify;
pub mod picker;
pub mod statusline;
pub mod which_key;

/// Truncate `s` on the right to at most `max_chars`, appending `…`.
pub fn truncate_ellipsis(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut indices = s.char_indices();
    if indices.nth(max_chars).is_none() {
        return s.to_owned();
    }
    if max_chars <= 1 {
        return "…".to_owned();
    }
    let cut = s
        .char_indices()
        .nth(max_chars - 1)
        .map_or(s.len(), |(idx, _)| idx);
    let mut out = String::with_capacity(cut + '…'.len_utf8());
    out.push_str(&s[..cut]);
    out.push('…');
    out
}

/// Truncate `s` on the left to at most `max_chars`, prepending `…`.
pub fn truncate_left_ellipsis(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_owned();
    }
    if max_chars <= 1 {
        return "…".to_owned();
    }
    let skip = total - (max_chars - 1);
    let start = s.char_indices().nth(skip).map_or(s.len(), |(idx, _)| idx);
    let mut out = String::with_capacity('…'.len_utf8() + (s.len() - start));
    out.push('…');
    out.push_str(&s[start..]);
    out
}

/// Truncate `s` to `max_chars`, keeping a trailing numeric token (e.g. `V11.5`,
/// `V4.5`) visible with a middle ellipsis when present.
pub fn truncate_preserve_suffix(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    if max_chars <= 5 {
        return truncate_ellipsis(s, max_chars);
    }
    if let Some((head, tail)) = s.rsplit_once(' ') {
        let tail_len = tail.chars().count();
        let has_digit = tail.chars().any(|c| c.is_ascii_digit());
        if has_digit && tail_len > 0 && tail_len + 2 < max_chars {
            let head_budget = max_chars - tail_len - 2;
            let prefix: String = head.chars().take(head_budget).collect();
            return format!("{prefix}… {tail}");
        }
    }
    truncate_ellipsis(s, max_chars)
}

/// 2px vertical scroll-position hairline placed along the right edge of overflowing lists.
#[allow(clippy::too_many_arguments)]
pub fn with_scroll_hairline<'a, M: 'a>(
    content: Element<'a, M>,
    start: usize,
    visible: usize,
    total: usize,
    height: Length,
    track_color: Color,
    thumb_color: Color,
) -> Element<'a, M> {
    if total <= visible {
        return content;
    }
    let max_scroll = total.saturating_sub(visible).max(1) as f32;
    let frac = (start as f32 / max_scroll).clamp(0.0, 1.0);
    let thumb_ratio = (visible.max(1) as f32 / total as f32).clamp(0.1, 1.0);
    let top_gap = ((1.0 - thumb_ratio) * frac * 100.0).round() as u16;
    let thumb_h = (thumb_ratio * 100.0).round().max(10.0) as u16;
    let bot_gap = 100u16.saturating_sub(top_gap + thumb_h);
    let bar = iced::widget::column![
        space::vertical().height(Length::FillPortion(top_gap.max(1))),
        container(space::horizontal().width(Length::Fixed(2.0)))
            .width(Length::Fixed(2.0))
            .height(Length::FillPortion(thumb_h.max(1)))
            .style(move |_| solid_fill(thumb_color)),
        space::vertical().height(Length::FillPortion(bot_gap.max(1))),
    ]
    .width(Length::Fixed(2.0))
    .height(height);
    let track = container(bar)
        .width(Length::Fixed(2.0))
        .height(height)
        .style(move |_| solid_fill(track_color));
    iced::widget::row![content, track]
        .width(Length::Fill)
        .height(Length::Shrink)
        ._boxed()
}

/// Flat solid container fill: no border, shadow, or radius (AGENTS.md).
pub fn solid_fill(color: Color) -> container::Style {
    container::Style {
        background: Some(Background::Color(color)),
        ..Default::default()
    }
}

/// Clamp a scroll offset into `0..total` for a viewport of `visible` rows,
/// returning `(start, end)` indices.
#[inline]
pub fn scroll_window(scroll: usize, visible: usize, total: usize) -> (usize, usize) {
    let max_scroll = total.saturating_sub(visible);
    let start = scroll.min(max_scroll);
    let end = (start + visible).min(total);
    (start, end)
}

/// Flat card fill with a sharp (0px-radius) border.
pub fn sharp_card_style(background: Color, border: Color, width: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(background)),
        border: sharp_border(border, width),
        ..Default::default()
    }
}

/// Transparent container with a sharp (0px-radius) border.
pub fn sharp_outline_style(border: Color, width: f32) -> container::Style {
    container::Style {
        border: sharp_border(border, width),
        ..Default::default()
    }
}

/// Slim header bar with bold title on the left and optional muted key hint on
/// the right, shared by floating cards and the page map overlay.
pub fn surface_header<'a, M: 'a>(
    ui: &UiTheme,
    title: &str,
    hint: Option<&str>,
    height: f32,
    pad_h: f32,
    background: Option<Color>,
    inner_w: f32,
) -> Element<'a, M> {
    let palette = &ui.palette;
    let hint_reserve = hint
        .map(|h| (h.chars().count() + 2) as f32 * ui.char_advance(ui.sizes.caption))
        .unwrap_or(0.0);
    let max_header_chars = ((inner_w - SPACING_MD * 2.0 - hint_reserve).max(40.0)
        / ui.char_advance(ui.sizes.overlay))
    .floor()
    .max(8.0) as usize;
    let header_title = truncate_ellipsis(title, max_header_chars);
    let mut header_row = row![
        text(header_title)
            .font(ui.bold_font())
            .size(ui.sizes.overlay)
            .color(to_iced_color(palette.base06))
            .wrapping(text::Wrapping::None)
            ._boxed(),
        space::horizontal().width(Length::Fill)._boxed(),
    ]
    .align_y(Vertical::Center)
    .width(Length::Fill);
    if let Some(h) = hint {
        header_row = header_row.push(
            text(h.to_owned())
                .font(ui.font())
                .size(ui.sizes.caption)
                .color(to_iced_color(palette.base04))
                .wrapping(text::Wrapping::None)
                ._boxed(),
        );
    }
    let mut c = container(header_row)
        .width(Length::Fill)
        .height(Length::Fixed(height))
        .padding([0.0, pad_h])
        .align_x(Horizontal::Left)
        .align_y(Vertical::Center)
        .clip(true);
    if let Some(bg) = background {
        c = c.style(move |_| solid_fill(bg));
    }
    c._boxed()
}

/// Compact bold caption section label with horizontal padding.
pub fn section_label<'a, M: 'a>(
    ui: &UiTheme,
    title: &'static str,
    color: Color,
    pad_h: f32,
) -> Element<'a, M> {
    container(
        text(title)
            .font(ui.bold_font())
            .size(ui.sizes.caption)
            .color(color)
            .wrapping(text::Wrapping::None),
    )
    .padding([SPACING_XS, pad_h])
    .width(Length::Fill)
    ._boxed()
}

/// Crisp physical `1px` horizontal hairline rule.
pub fn hairline_h<'a, M: 'a>(color: Color, hairline: f32) -> Element<'a, M> {
    container(space::horizontal().height(Length::Fixed(hairline)))
        .width(Length::Fill)
        .height(Length::Fixed(hairline))
        .style(move |_| solid_fill(color))
        ._boxed()
}

/// Shared link-hint badge used by both document links and library cards/rows so
/// colors, typography, padding, and typed-prefix dimming stay identical.
pub fn link_hint_badge<'a, M: 'a>(
    ui: &UiTheme,
    label: &str,
    typed: &str,
    is_external: bool,
) -> Element<'a, M> {
    let palette = &ui.palette;
    let size = ui.sizes.chrome;
    let hairline = ui.hairline();
    let background = to_iced_color(palette.base01);
    let border_color = to_iced_color(if is_external {
        palette.base0d
    } else {
        palette.base0a
    });
    let typed_color = to_iced_color(palette.base04);
    let badge_height = (size * 1.55).round().max(18.0);
    let (typed_part, remaining_part) = match label.strip_prefix(typed) {
        Some(rest) => (typed, rest),
        None => ("", label),
    };
    let mut label_row = row![].align_y(Vertical::Center);
    if !typed_part.is_empty() {
        label_row = label_row.push(
            text(typed_part.to_owned())
                .font(ui.font())
                .size(size)
                .color(typed_color)
                .wrapping(text::Wrapping::None),
        );
    }
    label_row = label_row.push(
        text(remaining_part.to_owned())
            .font(ui.bold_font())
            .size(size)
            .color(border_color)
            .wrapping(text::Wrapping::None),
    );
    container(label_row)
        .height(Length::Fixed(badge_height))
        .padding([0.0, SPACING_XS])
        .align_y(Vertical::Center)
        .style(move |_| sharp_card_style(background, border_color, hairline))
        ._boxed()
}

struct ClipLayer<'a, M> {
    inner: Element<'a, M>,
    offset_y: Option<f32>,
}

/// Hardware-clipped layer wrapper with vertical scroll translation for virtualized lists.
/// In Iced 0.14 `container().clip(true)` only narrows `viewport` without a GPU scissor,
/// so images and overflowing text can bleed out.
pub fn clip_layer_offset<'a, M: 'a>(inner: Element<'a, M>, offset_y: f32) -> Element<'a, M> {
    ClipLayer {
        inner,
        offset_y: Some(offset_y),
    }
    ._boxed()
}

impl<'a, M: 'a> widget::Meta for ClipLayer<'a, M> {}

impl<'a, M: 'a> Widget<M, iced::Theme, iced::Renderer> for ClipLayer<'a, M> {
    fn size(&self) -> Size<Length> {
        if self.offset_y.is_some() {
            Size::new(Length::Fill, Length::Fill)
        } else {
            self.inner.size()
        }
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) {
        if let Some(offset_y) = self.offset_y {
            let max = limits.bounds();
            let child_limits = layout::Limits::new(Size::ZERO, Size::new(max.width, f32::INFINITY));
            self.inner
                .layout(&mut tree.children[0], renderer, &child_limits);
            tree.children[0].translation = iced::Vector::new(0.0, -offset_y);
            tree.size = max;
        } else {
            self.inner.layout(&mut tree.children[0], renderer, limits);
            tree.size = tree.children[0].size;
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let Some(clipped) = layout.bounds().intersection(viewport) else {
            return;
        };
        if let Some((child_layout, _)) = layout.iter(&tree.children).next() {
            renderer.with_layer(clipped, |renderer| {
                self.inner.draw(
                    &tree.children[0],
                    renderer,
                    theme,
                    style,
                    child_layout,
                    cursor,
                    &clipped,
                );
            });
        }
    }

    fn diff(&mut self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_mut(&mut self.inner));
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        if let Some((child_layout, child_tree)) = layout.iter_mut(&mut tree.children).next() {
            self.inner
                .operate(child_tree, child_layout, viewport, renderer, operation);
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        let clipped_rect = layout.bounds().intersection(viewport);
        let clipped_cursor = if clipped_rect.is_some_and(|r| cursor.is_over(r)) {
            cursor
        } else {
            mouse::Cursor::Unavailable
        };
        if let Some((child_layout, child_tree)) = layout.iter_mut(&mut tree.children).next() {
            let eff_vp = clipped_rect.unwrap_or(Rectangle::with_size(Size::ZERO));
            self.inner.update(
                child_tree,
                event,
                child_layout,
                clipped_cursor,
                renderer,
                shell,
                &eff_vp,
            );
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let Some(clipped) = layout.bounds().intersection(viewport) else {
            return mouse::Interaction::None;
        };
        if !cursor.is_over(clipped) {
            return mouse::Interaction::None;
        }
        layout
            .iter(&tree.children)
            .next()
            .map(|(child_layout, _)| {
                self.inner.mouse_interaction(
                    &tree.children[0],
                    child_layout,
                    cursor,
                    &clipped,
                    renderer,
                )
            })
            .unwrap_or(mouse::Interaction::None)
    }
}
