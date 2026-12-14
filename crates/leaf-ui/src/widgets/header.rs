use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::Quad;
use iced::advanced::widget::{Tree, Widget};
use iced::advanced::{Renderer as _, renderer};
use iced::alignment::Vertical;
use iced::mouse;
use iced::widget::{container, row, space, text};
use iced::{Background, Border, Color, Element, Length, Rectangle, Shadow, Size};

use crate::theme::{SPACING_MD, UiTheme, sharp_border, to_iced};

pub fn header_bar<'a, M: 'a>(
    theme: &UiTheme,
    title: &str,
    chapter: Option<&str>,
    window_width: f32,
) -> Element<'a, M> {
    let p = &theme.palette;
    let show_chapter = window_width >= 480.0;
    let font = theme.font();
    let header_h = theme.header_height();

    // Budgets are fractions of the width *inside* the container padding,
    // so title + chapter + padding never exceed the window width.
    let avail_width = (window_width - 2.0 * SPACING_MD).max(0.0);
    let max_title_chars = ((avail_width * 0.55) / theme.char_advance(theme.sizes.header_title))
        .floor()
        .max(12.0) as usize;
    let title_str = truncate_ellipsis(title, max_title_chars);

    let title_widget = text(title_str)
        .font(font)
        .size(theme.sizes.header_title)
        .color(to_iced(p.base05))
        .wrapping(text::Wrapping::None);

    let mut bar = row![title_widget].align_y(Vertical::Center);
    bar = bar.push(space::horizontal().width(Length::Fill));

    if show_chapter && let Some(ch) = chapter {
        let max_ch_chars = ((avail_width * 0.45) / theme.char_advance(theme.sizes.header_chapter))
            .floor()
            .max(10.0) as usize;
        let ch_str = truncate_ellipsis(ch, max_ch_chars);
        bar = bar.push(
            text(ch_str)
                .font(font)
                .size(theme.sizes.header_chapter)
                .color(to_iced(p.base04))
                .wrapping(text::Wrapping::None),
        );
    }

    let bg = to_iced(p.base01);
    let border_col = to_iced(p.base03);
    container(bar)
        .width(Length::Fill)
        .height(Length::Fixed(header_h))
        .padding([0.0, SPACING_MD])
        .align_y(Vertical::Center)
        .style(move |_| container::Style {
            background: Some(Background::Color(bg)),
            border: sharp_border(border_col, 0.0),
            ..Default::default()
        })
        .into()
}

struct ProgressBarWidget {
    height: f32,
    hairline: f32,
    has_buffer: bool,
    progress: f32,
    ticks: Vec<f32>,
    track_col: Color,
    fill_col: Color,
    tick_past_col: Color,
    tick_future_col: Color,
    idle_rule_col: Color,
    idle_bg_col: Color,
}

impl<M> Widget<M, iced::Theme, iced::Renderer> for ProgressBarWidget {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fixed(self.height))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let max = limits.max();
        layout::Node::new(Size::new(max.width, self.height))
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return;
        }
        let mk_quad = |rect: Rectangle| Quad {
            bounds: rect,
            border: Border::default(),
            shadow: Shadow::default(),
            snap: true,
        };

        if !self.has_buffer {
            renderer.fill_quad(mk_quad(bounds), self.idle_bg_col);
            renderer.fill_quad(
                mk_quad(Rectangle {
                    x: bounds.x,
                    y: bounds.y,
                    width: bounds.width,
                    height: self.hairline,
                }),
                self.idle_rule_col,
            );
            return;
        }

        // Full-width track.
        renderer.fill_quad(mk_quad(bounds), self.track_col);

        // Local active progress fill.
        let pct = self.progress.clamp(0.0, 1.0);
        let fill_w = (bounds.width * pct).round().clamp(0.0, bounds.width);
        if fill_w > 0.0 {
            renderer.fill_quad(
                mk_quad(Rectangle {
                    x: bounds.x,
                    y: bounds.y,
                    width: fill_w,
                    height: bounds.height,
                }),
                self.fill_col,
            );
        }

        // Crisp physical-pixel chapter tick markings along the track.
        let tick_w = (self.hairline * 1.5).max(1.5);
        for &t in &self.ticks {
            let tx = (bounds.x + t * bounds.width)
                .clamp(bounds.x, (bounds.x + bounds.width - tick_w).max(bounds.x));
            let col = if t <= pct {
                self.tick_past_col
            } else {
                self.tick_future_col
            };
            renderer.fill_quad(
                mk_quad(Rectangle {
                    x: tx,
                    y: bounds.y,
                    width: tick_w,
                    height: bounds.height,
                }),
                col,
            );
        }
    }
}

impl<'a, M: 'a> From<ProgressBarWidget> for Element<'a, M> {
    fn from(w: ProgressBarWidget) -> Self {
        Element::new(w)
    }
}

/// Dedicated-height per-pane local progress bar (always active on every open buffer
/// pane) with crisp TOC chapter boundary ticks.
pub fn pane_top_progress_strip<'a, M: 'a>(
    theme: &UiTheme,
    has_buffer: bool,
    progress: f32,
    chapter_ticks: &[f32],
) -> Element<'a, M> {
    let p = &theme.palette;
    ProgressBarWidget {
        height: theme.progress_bar_height(),
        hairline: theme.hairline(),
        has_buffer,
        progress,
        ticks: chapter_ticks.to_vec(),
        track_col: to_iced(p.base02),
        fill_col: to_iced(p.base0d),
        tick_past_col: to_iced(p.base06),
        tick_future_col: to_iced(p.base04),
        idle_rule_col: to_iced(p.base03),
        idle_bg_col: to_iced(p.base00),
    }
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
