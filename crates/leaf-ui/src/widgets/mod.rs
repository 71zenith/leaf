use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{self, Tree, Widget};
use iced::advanced::{Renderer as _, Shell, renderer};
use iced::mouse;
use iced::widget::{container, row, space};
use iced::{Background, Color, Element, Event, Length, Rectangle, Size};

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

/// Crisp physical `1px` horizontal hairline rule.
pub fn hairline_h<'a, M: 'a>(color: Color, hairline: f32) -> Element<'a, M> {
    container(space::horizontal().height(Length::Fixed(hairline)))
        .width(Length::Fill)
        .height(Length::Fixed(hairline))
        .style(move |_| container::Style {
            background: Some(Background::Color(color)),
            ..Default::default()
        })
        ._boxed()
}

/// Two-tone sharp progress bar strip with pixel-rounded active fill.
pub fn progress_bar_strip<'a, M: 'a>(
    progress: f32,
    total_w: f32,
    height: f32,
    accent: Color,
    track: Color,
) -> Element<'a, M> {
    let fill_w = (total_w.max(0.0) * progress.clamp(0.0, 1.0)).round();
    if fill_w > 0.0 {
        row![
            container(space::horizontal().height(Length::Fixed(height)))
                .width(Length::Fixed(fill_w))
                .height(Length::Fixed(height))
                .style(move |_| container::Style {
                    background: Some(Background::Color(accent)),
                    ..Default::default()
                }),
            container(space::horizontal().height(Length::Fixed(height)))
                .width(Length::Fill)
                .height(Length::Fixed(height))
                .style(move |_| container::Style {
                    background: Some(Background::Color(track)),
                    ..Default::default()
                }),
        ]
        .width(Length::Fill)
        ._boxed()
    } else {
        container(space::horizontal().height(Length::Fixed(height)))
            .width(Length::Fill)
            .height(Length::Fixed(height))
            .style(move |_| container::Style {
                background: Some(Background::Color(track)),
                ..Default::default()
            })
            ._boxed()
    }
}

struct ClipLayer<'a, M> {
    inner: Element<'a, M>,
}

/// Hardware-clipped layer wrapper: in Iced 0.14 `container().clip(true)` only
/// narrows `viewport` and does not push a GPU scissor (`with_layer`), so
/// widgets such as `Image` or overflowing text can bleed past container bounds.
pub fn clip_layer<'a, M: 'a>(inner: Element<'a, M>) -> Element<'a, M> {
    ClipLayer { inner }._boxed()
}

impl<'a, M: 'a> widget::Meta for ClipLayer<'a, M> {}

impl<'a, M: 'a> Widget<M, iced::Theme, iced::Renderer> for ClipLayer<'a, M> {
    fn size(&self) -> Size<Length> {
        self.inner.size()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) {
        self.inner.layout(&mut tree.children[0], renderer, limits);
        tree.size = tree.children[0].size;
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
