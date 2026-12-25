use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::Quad;
use iced::advanced::widget::{Meta, Tree, Widget};
use iced::advanced::{Renderer as _, renderer};
use iced::alignment::{Alignment, Horizontal, Vertical};
use iced::mouse;
use iced::widget::{column, container, mouse_area, row, space, text};
use iced::{Border, Color, Element, Length, Rectangle, Shadow, Size};

use super::solid_fill;
use crate::theme::{SPACING_LG, SPACING_MD, SPACING_XS, UiTheme, to_iced_color};

pub fn header_bar<'a, M: Clone + 'a>(
    theme: &UiTheme,
    title: Option<&str>,
    chapter: Option<&str>,
    window_width: f32,
    menu_open: bool,
    on_menu: M,
    on_chapter: M,
) -> Element<'a, M> {
    let palette = &theme.palette;
    let show_chapter = window_width >= 320.0;
    let font = theme.font();
    let header_h = theme.header_height();

    // Budgets are fractions of the width inside container padding, leaving headroom
    // for the spacer and menu button.
    let avail_width = (window_width - 2.0 * SPACING_MD).max(0.0);
    let max_title_chars = ((avail_width * 0.50) / theme.char_advance(theme.sizes.chrome))
        .floor()
        .max(12.0) as usize;
    // Welcome/library panes pass no title, leaving only the chapter/filter slot and menu button.
    let mut bar = row![].align_y(Vertical::Center);
    if let Some(title) = title {
        let title_str = super::truncate_ellipsis(title, max_title_chars);
        bar = bar.push(
            text(title_str)
                .font(font)
                .size(theme.sizes.chrome)
                .color(to_iced_color(palette.base05))
                .wrapping(text::Wrapping::None)
                ._boxed(),
        );
    }
    bar = bar.push(space::horizontal().width(Length::Fill)._boxed());

    // Squared 3px dots render in any font and fit the header height, where text
    // glyphs would clip at the container edge.
    let dot_color = if menu_open {
        to_iced_color(palette.base0d)
    } else {
        to_iced_color(palette.base05)
    };
    let dot = move |c| {
        container(
            space::horizontal()
                .width(Length::Fixed(3.0))
                .height(Length::Fixed(3.0)),
        )
        .style(move |_| solid_fill(c))
        ._boxed()
    };
    let menu_button = mouse_area(
        container(
            column![dot(dot_color), dot(dot_color), dot(dot_color)]
                .spacing(3.0)
                .align_x(Alignment::Center),
        )
        .padding([SPACING_XS, SPACING_MD])
        .align_y(Vertical::Center)
        .align_x(Horizontal::Center),
    )
    .on_press(on_menu)
    ._boxed();

    if show_chapter && let Some(ch) = chapter {
        let max_ch_chars = ((avail_width * 0.38) / theme.char_advance(theme.sizes.chrome))
            .floor()
            .max(10.0) as usize;
        let ch_str = super::truncate_ellipsis(ch, max_ch_chars);
        bar = bar.push(
            mouse_area(
                text(ch_str)
                    .font(font)
                    .size(theme.sizes.chrome)
                    .color(to_iced_color(palette.base04))
                    .wrapping(text::Wrapping::None),
            )
            .on_press(on_chapter.clone())
            ._boxed(),
        );
    }
    bar = bar.push(
        space::horizontal()
            .width(Length::Fixed(SPACING_LG))
            ._boxed(),
    );
    bar = bar.push(menu_button);

    let background = to_iced_color(palette.base01);
    container(bar)
        .width(Length::Fill)
        .height(Length::Fixed(header_h))
        .clip(true)
        .padding([0.0, SPACING_MD])
        .align_y(Vertical::Center)
        .style(move |_| solid_fill(background))
        ._boxed()
}

struct ProgressBarWidget {
    height: f32,
    hairline: f32,
    has_buffer: bool,
    progress: f32,
    ticks: Vec<f32>,
    track_color: Color,
    fill_color: Color,
    tick_past_color: Color,
    tick_future_color: Color,
    idle_rule_color: Color,
    idle_bg_color: Color,
}

impl Meta for ProgressBarWidget {}

impl<M> Widget<M, iced::Theme, iced::Renderer> for ProgressBarWidget {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fixed(self.height))
    }

    fn layout(&mut self, tree: &mut Tree, _renderer: &iced::Renderer, limits: &layout::Limits) {
        let max = limits.bounds();
        tree.size = Size::new(max.width, self.height);
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout,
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
            renderer.fill_quad(mk_quad(bounds), self.idle_bg_color);
            renderer.fill_quad(
                mk_quad(Rectangle {
                    x: bounds.x,
                    y: bounds.y,
                    width: bounds.width,
                    height: self.hairline,
                }),
                self.idle_rule_color,
            );
            return;
        }

        renderer.fill_quad(mk_quad(bounds), self.track_color);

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
                self.fill_color,
            );
        }

        let tick_w = (self.hairline * 1.5).max(1.5);
        for &t in &self.ticks {
            let tx = (bounds.x + t * bounds.width)
                .clamp(bounds.x, (bounds.x + bounds.width - tick_w).max(bounds.x));
            let col = if t <= pct {
                self.tick_past_color
            } else {
                self.tick_future_color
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
        w._boxed()
    }
}

/// Dedicated-height per-pane progress bar (active on every buffer pane) with TOC chapter ticks.
pub fn pane_top_progress_strip<'a, M: 'a>(
    theme: &UiTheme,
    has_buffer: bool,
    is_active: bool,
    progress: f32,
    chapter_ticks: &[f32],
) -> Element<'a, M> {
    let palette = &theme.palette;
    ProgressBarWidget {
        height: theme.progress_bar_height(),
        hairline: theme.hairline(),
        has_buffer,
        progress,
        ticks: chapter_ticks.to_vec(),
        track_color: to_iced_color(palette.base02),
        fill_color: to_iced_color(if is_active {
            palette.base0d
        } else {
            palette.base04
        }),
        tick_past_color: to_iced_color(palette.base06),
        tick_future_color: to_iced_color(palette.base04),
        idle_rule_color: to_iced_color(palette.base03),
        idle_bg_color: to_iced_color(palette.base00),
    }
    ._boxed()
}

/// Compact flat progress bar strip backed by the same `ProgressBarWidget` used
/// under the pane header (without chapter ticks).
pub fn simple_progress_bar<'a, M: 'a>(
    theme: &UiTheme,
    progress: f32,
    height: f32,
    accent: iced::Color,
    track: iced::Color,
) -> Element<'a, M> {
    ProgressBarWidget {
        height: height.max(theme.progress_bar_height()),
        hairline: theme.hairline(),
        has_buffer: true,
        progress,
        ticks: Vec::new(),
        track_color: track,
        fill_color: accent,
        tick_past_color: accent,
        tick_future_color: track,
        idle_rule_color: track,
        idle_bg_color: track,
    }
    ._boxed()
}
