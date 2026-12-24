use std::collections::HashMap;

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{self, Tree, Widget};
use iced::advanced::{Renderer as _, Shell, renderer};
use iced::alignment::{Horizontal, Vertical};
use iced::mouse;
use iced::widget::{column, container, image as iced_image, mouse_area, row, space, stack, text};
use iced::{Background, ContentFit, Element, Event, Length, Padding, Rectangle, Size};

struct VerticalOffset<'a, M> {
    inner: Element<'a, M>,
    offset_y: f32,
}

impl<'a, M: 'a> widget::Meta for VerticalOffset<'a, M> {}

impl<'a, M: 'a> Widget<M, iced::Theme, iced::Renderer> for VerticalOffset<'a, M> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) {
        let max = limits.bounds();
        let child_limits = layout::Limits::new(Size::ZERO, Size::new(max.width, f32::INFINITY));
        self.inner
            .layout(&mut tree.children[0], renderer, &child_limits);
        tree.children[0].translation = iced::Vector::new(0.0, -self.offset_y);
        tree.size = max;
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

impl<'a, M: 'a> From<VerticalOffset<'a, M>> for Element<'a, M> {
    fn from(w: VerticalOffset<'a, M>) -> Self {
        w._boxed()
    }
}

use leaf_core::config::LibraryViewMode;
use leaf_core::library::{
    LIBRARY_CARD_GAP, LIBRARY_CARD_META_H, LIBRARY_LIST_ROW_H, LIBRARY_SECTION_HEADER_H,
    LibraryItem, LibrarySection, LibraryState,
};
use leaf_core::pane::PaneId;

use super::solid_fill;
use crate::theme::{
    SPACING_LG, SPACING_MD, SPACING_SM, SPACING_XS, UiTheme, sharp_border, to_iced_color,
};

/// Config-derived lookups shared by every library item.
pub struct LibraryAssets<'a> {
    pub format_priority: &'a [String],
    pub covers: &'a HashMap<String, iced_image::Handle>,
}

/// One library item as drawn in a grid card or list row.
struct ItemCard<'a> {
    item: &'a LibraryItem,
    section_kind: leaf_core::library::SectionKind,
    selected: bool,
    cover_handle: Option<iced_image::Handle>,
}

/// Resolved colors and hairline width for a list row.
#[derive(Clone, Copy)]
struct RowStyle {
    selected_background: iced::Color,
    accent: iced::Color,
    divider_color: iced::Color,
    primary_foreground: iced::Color,
    active_foreground: iced::Color,
    secondary_foreground: iced::Color,
    muted_foreground: iced::Color,
    hairline: f32,
}

pub fn library_pane_view<'a, M: Clone + 'a>(
    ui: &UiTheme,
    pane_id: PaneId,
    library: &LibraryState,
    pane_size: (f32, f32),
    assets: LibraryAssets<'_>,
    on_click_item: impl Fn(PaneId, String) -> M + Copy + 'a,
    on_focus_pane: M,
) -> Element<'a, M> {
    let LibraryAssets {
        format_priority,
        covers,
    } = assets;
    let palette = &ui.palette;
    let hairline = ui.hairline();
    let font = ui.font();
    let void_background = to_iced_color(palette.base00);
    let surface = to_iced_color(palette.base01);
    let selected_background = to_iced_color(palette.base02);
    let divider_color = to_iced_color(palette.base03);
    let accent = to_iced_color(palette.base0d);
    let primary_foreground = to_iced_color(palette.base05);
    let active_foreground = to_iced_color(palette.base06);
    let secondary_foreground = to_iced_color(palette.base04);
    let muted_foreground = to_iced_color(palette.base0f);

    let (pane_w, pane_h) = pane_size;
    let filter_bar_h = if library.filter_editing { 26.0 } else { 0.0 };
    let body_h = (pane_h - filter_bar_h).max(80.0);
    let inner_w = (pane_w - SPACING_LG * 2.0).max(160.0);
    let cols = library.cols_for_width(pane_w);
    let selected_key = library.selected_key.as_deref();

    let body: Element<'a, M> = if library.loading && library.all_items.is_empty() {
        container(
            text("Loading library…")
                .font(font)
                .size(ui.sizes.picker)
                .color(secondary_foreground),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        ._boxed()
    } else if library.visible_sections.is_empty() {
        let empty_msg = if !library.filter_query.is_empty() {
            "No matching books — press Esc to clear filter"
        } else {
            "No books yet — set [calibre].library_path in config.toml or open a document"
        };
        container(
            text(empty_msg)
                .font(font)
                .size(ui.sizes.overlay)
                .color(secondary_foreground),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        ._boxed()
    } else {
        let mut content = column![].width(Length::Fill);
        let mut y_cursor = SPACING_SM;
        let vis_top = library.scroll_y;
        let vis_bot = library.scroll_y + body_h;
        let mut first_drawn_y: Option<f32> = None;

        let label_advance = ui.char_advance(ui.sizes.picker);

        for section in &library.visible_sections {
            if section.items.is_empty() {
                continue;
            }
            let header_top = y_cursor;
            let header_bot = y_cursor + LIBRARY_SECTION_HEADER_H;
            y_cursor = header_bot;
            if library.view_mode == LibraryViewMode::Grid {
                y_cursor += SPACING_SM;
            }

            if header_bot > vis_top && header_top < vis_bot {
                if first_drawn_y.is_none() {
                    first_drawn_y = Some(header_top);
                    let gap = (header_top - vis_top).max(0.0);
                    if gap > 0.5 {
                        content =
                            content.push(space::vertical().height(Length::Fixed(gap))._boxed());
                    }
                }
                content = content.push(section_header(
                    ui,
                    section,
                    inner_w,
                    primary_foreground,
                    secondary_foreground,
                    divider_color,
                    hairline,
                ));
                if library.view_mode == LibraryViewMode::Grid {
                    content =
                        content.push(space::vertical().height(Length::Fixed(SPACING_SM))._boxed());
                }
            }

            let row_h = match library.view_mode {
                LibraryViewMode::Grid => library.grid_card_height() + LIBRARY_CARD_GAP,
                LibraryViewMode::List => LIBRARY_LIST_ROW_H,
            };

            for chunk in section.items.chunks(cols) {
                let row_top = y_cursor;
                let row_bot = y_cursor + row_h;
                y_cursor = row_bot;
                if row_bot <= vis_top || row_top >= vis_bot {
                    continue;
                }
                if first_drawn_y.is_none() {
                    first_drawn_y = Some(row_top);
                    let gap = (row_top - vis_top).max(0.0);
                    if gap > 0.5 {
                        content =
                            content.push(space::vertical().height(Length::Fixed(gap))._boxed());
                    }
                }

                match library.view_mode {
                    LibraryViewMode::Grid => {
                        let card_w = library.card_width;
                        let cover_h = library.card_cover_height();
                        let mut cards_row = row![].spacing(LIBRARY_CARD_GAP);
                        for &item_idx in chunk {
                            let item = &library.all_items[item_idx];
                            let is_selected = selected_key == Some(item.key.as_str());
                            let cover_handle = covers.get(&item.key).cloned();
                            cards_row = cards_row.push(grid_card(
                                ui,
                                pane_id,
                                ItemCard {
                                    item,
                                    section_kind: section.kind,
                                    selected: is_selected,
                                    cover_handle,
                                },
                                (card_w, cover_h),
                                format_priority,
                                on_click_item,
                            ));
                        }
                        content = content.push(cards_row._boxed()).push(
                            space::vertical()
                                .height(Length::Fixed(LIBRARY_CARD_GAP))
                                ._boxed(),
                        );
                    }
                    LibraryViewMode::List => {
                        for &item_idx in chunk {
                            let item = &library.all_items[item_idx];
                            let is_selected = selected_key == Some(item.key.as_str());
                            let cover_handle = covers.get(&item.key).cloned();
                            content = content.push(list_row(
                                ui,
                                pane_id,
                                ItemCard {
                                    item,
                                    section_kind: section.kind,
                                    selected: is_selected,
                                    cover_handle,
                                },
                                (inner_w, label_advance),
                                format_priority,
                                RowStyle {
                                    selected_background,
                                    accent,
                                    divider_color,
                                    primary_foreground,
                                    active_foreground,
                                    secondary_foreground,
                                    muted_foreground,
                                    hairline,
                                },
                                on_click_item,
                            ));
                        }
                    }
                }
            }
            y_cursor += SPACING_MD;
            if first_drawn_y.is_some() && y_cursor < vis_bot {
                content =
                    content.push(space::vertical().height(Length::Fixed(SPACING_MD))._boxed());
            }
        }

        let offset_y = first_drawn_y
            .map(|y0| (vis_top - y0).max(0.0))
            .unwrap_or(0.0);
        let shifted: Element<'a, M> = VerticalOffset {
            inner: content._boxed(),
            offset_y,
        }
        ._boxed();

        // Hardware-clip the scrolling body to the pane area (on top of VerticalOffset's
        // layer clip) so edge rows cannot bleed into the header or statusline.
        super::clip_layer(
            container(shifted)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding([0.0, SPACING_LG])
                .clip(true)
                ._boxed(),
        )
    };

    let mut root_column = column![body].width(Length::Fill).height(Length::Fill);

    if library.filter_editing {
        let match_count = format!("{} matches", library.total_visible_items());
        let match_count_width =
            match_count.chars().count() as f32 * ui.char_advance(ui.sizes.chrome);
        let prompt_avail = (inner_w - match_count_width - SPACING_LG).max(40.0);
        let max_prompt_chars = (prompt_avail / ui.char_advance(ui.sizes.picker))
            .floor()
            .max(8.0) as usize;
        let raw_prompt = format!("/ {}_", library.filter_query);
        let prompt_line = super::truncate_left_ellipsis(&raw_prompt, max_prompt_chars);
        let bar_content = container(
            row![
                container(
                    text(prompt_line)
                        .font(font)
                        .size(ui.sizes.picker)
                        .color(active_foreground)
                        .wrapping(text::Wrapping::None),
                )
                .width(Length::Fill)
                .clip(true),
                text(match_count)
                    .font(font)
                    .size(ui.sizes.chrome)
                    .color(secondary_foreground)
                    .wrapping(text::Wrapping::None),
            ]
            .spacing(SPACING_SM)
            .align_y(Vertical::Center),
        )
        .width(Length::Fill)
        .height(Length::Fixed((26.0 - hairline).max(1.0)))
        .padding([0.0, SPACING_MD])
        .align_y(Vertical::Center)
        .clip(true)
        .style(move |_| solid_fill(surface));
        let filter_bar = column![super::hairline_h(accent, hairline), bar_content]
            .width(Length::Fill)
            .height(Length::Fixed(26.0));
        root_column = root_column.push(filter_bar._boxed());
    }

    mouse_area(
        container(root_column)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| solid_fill(void_background)),
    )
    .on_press(on_focus_pane)
    ._boxed()
}

fn section_header<'a, M: 'a>(
    ui: &UiTheme,
    section: &LibrarySection,
    inner_w: f32,
    primary_foreground: iced::Color,
    secondary_foreground: iced::Color,
    divider_color: iced::Color,
    hairline: f32,
) -> Element<'a, M> {
    let bold_font = ui.bold_font();
    let font = ui.font();
    let section_count_label = format!("{}", section.items.len());
    let count_width = section_count_label.chars().count() as f32 * ui.char_advance(ui.sizes.chrome);
    let title_budget = (inner_w - count_width - SPACING_LG).max(40.0);
    let max_section_chars = (title_budget / ui.char_advance(ui.sizes.chrome))
        .floor()
        .max(6.0) as usize;
    let section_title = super::truncate_ellipsis(&section.name.to_uppercase(), max_section_chars);

    let header_row = row![
        container(
            text(section_title)
                .font(bold_font)
                .size(ui.sizes.chrome)
                .color(primary_foreground)
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fill)
        .clip(true),
        text(section_count_label)
            .font(font)
            .size(ui.sizes.chrome)
            .color(secondary_foreground)
            .wrapping(text::Wrapping::None),
    ]
    .spacing(SPACING_SM)
    .width(Length::Fill)
    .height(Length::Fixed(LIBRARY_SECTION_HEADER_H - hairline))
    .align_y(Vertical::Center);

    let rule = super::hairline_h(divider_color, hairline);

    column![header_row, rule]
        .width(Length::Fill)
        .height(Length::Fixed(LIBRARY_SECTION_HEADER_H))
        ._boxed()
}

fn grid_card<'a, M: Clone + 'a>(
    ui: &UiTheme,
    pane_id: PaneId,
    card: ItemCard<'_>,
    (card_w, cover_h): (f32, f32),
    format_priority: &[String],
    on_click_item: impl Fn(PaneId, String) -> M + Copy + 'a,
) -> Element<'a, M> {
    let ItemCard {
        item,
        section_kind,
        selected,
        cover_handle,
    } = card;
    let palette = &ui.palette;
    let hairline = ui.hairline();
    let font = ui.font();
    let border_color = to_iced_color(if selected {
        palette.base0d
    } else {
        palette.base03
    });
    let well_background = to_iced_color(palette.base00);
    let divider_color = to_iced_color(palette.base03);
    let placeholder_background = to_iced_color(palette.base01);
    let footer_background = to_iced_color(if selected {
        palette.base02
    } else {
        palette.base01
    });
    let accent = to_iced_color(palette.base0d);
    let track_background = to_iced_color(palette.base02);

    let title_color = to_iced_color(if item.is_missing() {
        palette.base0f
    } else if selected {
        palette.base06
    } else {
        palette.base05
    });
    let sub_color = to_iced_color(if item.is_missing() {
        palette.base0f
    } else if selected {
        palette.base0d
    } else {
        palette.base04
    });

    let cover_el: Element<'a, M> = if let Some(handle) = cover_handle {
        container(
            iced_image(handle)
                .content_fit(ContentFit::Contain)
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(move |_| solid_fill(well_background))
        ._boxed()
    } else {
        container(
            text(item.primary_format_str(format_priority))
                .font(font)
                .size(ui.sizes.chrome)
                .color(to_iced_color(palette.base0f))
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(move |_| solid_fill(placeholder_background))
        ._boxed()
    };

    let well: Element<'a, M> = if item.progress > 0.001 {
        let prog_strip = container(super::progress_bar_strip(
            item.progress,
            card_w - hairline * 2.0,
            ui.progress_bar_height(),
            accent,
            track_background,
        ))
        .width(Length::Fill)
        .height(Length::Fixed(cover_h))
        .align_y(Vertical::Bottom);

        stack([cover_el, prog_strip._boxed()])
            .width(Length::Fill)
            .height(Length::Fixed(cover_h))
            ._boxed()
    } else {
        container(cover_el)
            .width(Length::Fill)
            .height(Length::Fixed(cover_h))
            ._boxed()
    };

    let title_sz = ui.sizes.picker;
    let sub_sz = ui.sizes.picker_marginalia();
    let title_adv = ui.char_advance(title_sz);
    let sub_adv = ui.char_advance(sub_sz);
    let chars_per_line = ((card_w - 14.0) / title_adv).floor().max(8.0) as usize;
    let sub_chars = ((card_w - 14.0) / sub_adv).floor().max(8.0) as usize;
    let (line1, line2) = wrap_two_lines(item.title(), chars_per_line);
    let sub = super::truncate_ellipsis(
        &item.grid_subtitle(section_kind, format_priority),
        sub_chars,
    );

    let meta = container(
        column![
            text(line1)
                .font(font)
                .size(title_sz)
                .color(title_color)
                .wrapping(text::Wrapping::None),
            text(line2)
                .font(font)
                .size(title_sz)
                .color(title_color)
                .wrapping(text::Wrapping::None),
            text(sub)
                .font(font)
                .size(sub_sz)
                .color(sub_color)
                .wrapping(text::Wrapping::None),
        ]
        .spacing(1.0),
    )
    .width(Length::Fill)
    .height(Length::Fixed((LIBRARY_CARD_META_H - hairline).max(1.0)))
    .padding(Padding::from([SPACING_XS, SPACING_SM]))
    .clip(true)
    .style(move |_| solid_fill(footer_background));

    let meta_divider = super::hairline_h(divider_color, hairline);
    let card = container(column![well, meta_divider, meta].width(Length::Fill))
        .width(Length::Fixed(card_w))
        .height(Length::Fixed(cover_h + LIBRARY_CARD_META_H))
        .clip(true)
        .style(move |_| container::Style {
            border: sharp_border(border_color, hairline),
            ..Default::default()
        });

    mouse_area(card)
        .on_press(on_click_item(pane_id, item.key.clone()))
        ._boxed()
}

fn list_row<'a, M: Clone + 'a>(
    ui: &UiTheme,
    pane_id: PaneId,
    card: ItemCard<'_>,
    (inner_w, label_advance): (f32, f32),
    format_priority: &[String],
    style: RowStyle,
    on_click_item: impl Fn(PaneId, String) -> M + Copy + 'a,
) -> Element<'a, M> {
    let ItemCard {
        item,
        section_kind,
        selected,
        cover_handle,
    } = card;
    let RowStyle {
        selected_background,
        accent,
        divider_color,
        primary_foreground,
        active_foreground,
        secondary_foreground,
        muted_foreground,
        hairline,
    } = style;
    let font = ui.font();
    let placeholder_background = to_iced_color(ui.palette.base01);
    let strip_color = if selected {
        accent
    } else {
        iced::Color::TRANSPARENT
    };
    let strip = container(space::vertical().width(Length::Fixed(2.0)))
        .width(Length::Fixed(2.0))
        .height(Length::Fill)
        .style(move |_| solid_fill(strip_color));

    let mini_cover: Element<'a, M> = if let Some(handle) = cover_handle {
        container(
            iced_image(handle)
                .content_fit(ContentFit::Contain)
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fixed(26.0))
        .height(Length::Fixed(38.0))
        .align_x(Horizontal::Center)
        .align_y(Vertical::Center)
        .style(move |_| container::Style {
            border: sharp_border(divider_color, hairline),
            ..Default::default()
        })
        ._boxed()
    } else {
        container(space::horizontal().width(Length::Fixed(26.0)))
            .width(Length::Fixed(26.0))
            .height(Length::Fixed(38.0))
            .style(move |_| container::Style {
                background: Some(Background::Color(placeholder_background)),
                border: sharp_border(divider_color, hairline),
                ..Default::default()
            })
            ._boxed()
    };

    let show_vol = inner_w >= 320.0;
    let reserved_w = if show_vol { 230.0 } else { 145.0 };
    let title_budget = ((inner_w - reserved_w) / label_advance).floor().max(8.0) as usize;
    let title_color = if item.is_missing() {
        muted_foreground
    } else if selected {
        active_foreground
    } else {
        primary_foreground
    };
    let auth_color = if item.is_missing() {
        muted_foreground
    } else {
        secondary_foreground
    };

    let title_block = container(
        column![
            text(super::truncate_ellipsis(item.title(), title_budget))
                .font(font)
                .size(ui.sizes.picker)
                .color(title_color)
                .wrapping(text::Wrapping::None),
            text(super::truncate_ellipsis(
                &item.authors_display(),
                title_budget + 4
            ))
            .font(font)
            .size(ui.sizes.chrome)
            .color(auth_color)
            .wrapping(text::Wrapping::None),
        ]
        .width(Length::Fill)
        .spacing(1.0),
    )
    .width(Length::Fill)
    .clip(true);

    let sub_adv = ui.char_advance(ui.sizes.chrome).max(1.0);
    let vol_chars = (76.0 / sub_adv).floor().max(5.0) as usize;
    let fmt_chars = (86.0 / sub_adv).floor().max(6.0) as usize;
    let volume_text = super::truncate_ellipsis(&item.list_volume_column(section_kind), vol_chars);
    let format_progress =
        super::truncate_ellipsis(&item.list_format_progress(format_priority), fmt_chars);

    let mut main_row = row![
        strip,
        space::horizontal().width(Length::Fixed(SPACING_SM)),
        mini_cover,
        space::horizontal().width(Length::Fixed(SPACING_MD)),
        title_block,
    ];
    if show_vol {
        main_row = main_row.push(
            container(
                text(volume_text)
                    .font(font)
                    .size(ui.sizes.chrome)
                    .color(secondary_foreground)
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Fixed(80.0))
            .align_x(Horizontal::Right)
            .clip(true)
            ._boxed(),
        );
    }
    let main_row = main_row
        .push(
            container(
                text(format_progress)
                    .font(font)
                    .size(ui.sizes.chrome)
                    .color(if item.is_missing() {
                        muted_foreground
                    } else {
                        secondary_foreground
                    })
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Fixed(90.0))
            .align_x(Horizontal::Right)
            .clip(true)
            ._boxed(),
        )
        .push(
            space::horizontal()
                .width(Length::Fixed(SPACING_SM))
                ._boxed(),
        )
        .width(Length::Fill)
        .height(Length::Fixed(LIBRARY_LIST_ROW_H - hairline))
        .align_y(Vertical::Center);

    let row_bg = container(main_row)
        .width(Length::Fill)
        .height(Length::Fixed(LIBRARY_LIST_ROW_H - hairline))
        .clip(true)
        .style(move |_| container::Style {
            background: selected.then_some(Background::Color(selected_background)),
            ..Default::default()
        });

    let divider = super::hairline_h(divider_color, hairline);

    mouse_area(
        column![row_bg, divider]
            .width(Length::Fill)
            .height(Length::Fixed(LIBRARY_LIST_ROW_H)),
    )
    .on_press(on_click_item(pane_id, item.key.clone()))
    ._boxed()
}

fn wrap_two_lines(s: &str, max_per_line: usize) -> (String, String) {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_per_line {
        return (s.to_owned(), String::new());
    }
    // Prefer breaking at whitespace within first line budget.
    let break_pos = chars[..max_per_line]
        .iter()
        .rposition(|c| c.is_whitespace())
        .filter(|&p| p >= max_per_line / 3)
        .unwrap_or(max_per_line);
    let line1: String = chars[..break_pos]
        .iter()
        .collect::<String>()
        .trim_end()
        .to_owned();
    let rest: String = chars[break_pos..]
        .iter()
        .collect::<String>()
        .trim_start()
        .to_owned();
    let line2 = super::truncate_ellipsis(&rest, max_per_line);
    (line1, line2)
}
