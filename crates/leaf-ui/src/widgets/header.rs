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

    // Budgets are fractions of the width *inside* the container padding,
    // leaving headroom for the spacer + three-dot button at the right.
    let avail_width = (window_width - 2.0 * SPACING_MD).max(0.0);
    let max_title_chars = ((avail_width * 0.50) / theme.char_advance(theme.sizes.chrome))
        .floor()
        .max(12.0) as usize;
    // No title text on welcome/library panes (None): the bar shows
    // only the (optional) chapter/filter slot and the menu button.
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

    // Small vertical three-dot quick-settings button (top-right).
    // Squared 3px dots: guaranteed to render in any font and to fit
    // the header height (text glyphs clip at the container edge).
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

struct ProgressBarWidget<M> {
    height: f32,
    hairline: f32,
    has_buffer: bool,
    progress: f32,
    total_pages: u32,
    ticks: Vec<f32>,
    track_color: Color,
    fill_color: Color,
    tick_past_color: Color,
    tick_future_color: Color,
    idle_rule_color: Color,
    idle_bg_color: Color,
    on_scrub: Option<Box<dyn Fn(f32) -> M>>,
}

impl<M> Meta for ProgressBarWidget<M> {}

impl<M> Widget<M, iced::Theme, iced::Renderer> for ProgressBarWidget<M> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fixed(self.height))
    }

    fn layout(&mut self, tree: &mut Tree, _renderer: &iced::Renderer, limits: &layout::Limits) {
        let max = limits.bounds();
        tree.size = Size::new(max.width, self.height);
    }

    fn update(
        &mut self,
        _tree: &mut Tree,
        event: &iced::Event,
        layout: Layout,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        shell: &mut iced::advanced::Shell<'_, M>,
        _viewport: &Rectangle,
    ) {
        if !self.has_buffer {
            return;
        }
        let Some(ref on_scrub) = self.on_scrub else {
            return;
        };
        if let iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event
            && let Some(point) = cursor.position_in(layout.bounds())
        {
            let w = layout.bounds().width.max(1.0);
            let frac = (point.x / w).clamp(0.0, 1.0);
            shell.publish(on_scrub(frac));
            shell.capture_event();
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if self.has_buffer && self.on_scrub.is_some() && cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout,
        cursor: mouse::Cursor,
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

        // Subtle hover indicator + page readout when hovering the progress strip.
        if let Some(pos) = cursor.position_in(bounds) {
            let hx =
                (bounds.x + pos.x).clamp(bounds.x, (bounds.x + bounds.width - 2.0).max(bounds.x));
            renderer.fill_quad(
                mk_quad(Rectangle {
                    x: hx,
                    y: bounds.y,
                    width: 2.0,
                    height: bounds.height,
                }),
                self.tick_past_color,
            );
            if self.total_pages > 0 {
                use iced::advanced::text::Renderer as _;
                let frac = (pos.x / bounds.width.max(1.0)).clamp(0.0, 1.0);
                let page_num =
                    ((self.total_pages.saturating_sub(1) as f32) * frac).round() as u32 + 1;
                let label = format!("p.{page_num}");
                let tip_w = 56.0_f32;
                let tip_h = 18.0_f32;
                let tip_x = (hx - tip_w * 0.5).clamp(
                    bounds.x + 2.0,
                    (bounds.x + bounds.width - tip_w - 2.0).max(bounds.x + 2.0),
                );
                let tip_y = bounds.y + bounds.height + 2.0;
                renderer.fill_quad(
                    Quad {
                        bounds: Rectangle {
                            x: tip_x,
                            y: tip_y,
                            width: tip_w,
                            height: tip_h,
                        },
                        border: Border {
                            color: self.idle_rule_color,
                            width: self.hairline,
                            radius: 0.0.into(),
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    self.idle_bg_color,
                );
                renderer.fill_text(
                    iced::advanced::text::Text {
                        content: label,
                        bounds: Size::new(tip_w, tip_h),
                        size: iced::Pixels(12.0),
                        line_height: iced::advanced::text::LineHeight::default(),
                        font: iced::Font::MONOSPACE,
                        align_x: Horizontal::Center.into(),
                        align_y: Vertical::Center,
                        shaping: iced::advanced::text::Shaping::Basic,
                        wrapping: iced::advanced::text::Wrapping::None,
                        ellipsis: iced::advanced::text::Ellipsis::None,
                        hint_factor: None,
                    },
                    iced::Point::new(tip_x + tip_w * 0.5, tip_y + tip_h * 0.5),
                    self.tick_past_color,
                    Rectangle {
                        x: tip_x,
                        y: tip_y,
                        width: tip_w,
                        height: tip_h,
                    },
                );
            }
        }
    }
}

impl<'a, M: 'a> From<ProgressBarWidget<M>> for Element<'a, M> {
    fn from(w: ProgressBarWidget<M>) -> Self {
        w._boxed()
    }
}

/// Dedicated-height per-pane local progress bar (always active on every open buffer
/// pane) with crisp TOC chapter boundary ticks and click-to-jump scrubbing.
pub fn pane_top_progress_strip<'a, M: 'a>(
    theme: &UiTheme,
    has_buffer: bool,
    is_active: bool,
    progress: f32,
    total_pages: u32,
    chapter_ticks: &[f32],
    on_scrub: impl Fn(f32) -> M + 'static,
) -> Element<'a, M> {
    let palette = &theme.palette;
    ProgressBarWidget {
        height: theme.progress_bar_height(),
        hairline: theme.hairline(),
        has_buffer,
        progress,
        total_pages,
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
        on_scrub: Some(Box::new(on_scrub)),
    }
    ._boxed()
}
