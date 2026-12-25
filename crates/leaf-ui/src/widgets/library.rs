use std::collections::HashMap;

use iced::advanced::widget::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, image as iced_image, mouse_area, row, space, stack, text};
use iced::{Background, ContentFit, Element, Length, Padding};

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
    pub hints: Option<&'a HashMap<String, String>>,
}

/// One library item as drawn in a grid card or list row.
struct ItemCard<'a> {
    item: &'a LibraryItem,
    section_kind: leaf_core::library::SectionKind,
    selected: bool,
    cover_handle: Option<iced_image::Handle>,
    hint_label: Option<&'a str>,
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
        hints,
    } = assets;
    let palette = &ui.palette;
    let hairline = ui.hairline();
    let font = ui.font();
    let void_background = to_iced_color(palette.base00);
    let selected_background = to_iced_color(palette.base02);
    let divider_color = to_iced_color(palette.base03);
    let accent = to_iced_color(palette.base0d);
    let primary_foreground = to_iced_color(palette.base05);
    let active_foreground = to_iced_color(palette.base06);
    let secondary_foreground = to_iced_color(palette.base04);
    let muted_foreground = to_iced_color(palette.base0f);

    let (pane_w, pane_h) = pane_size;
    let body_h = pane_h.max(80.0);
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
                            let hint_label =
                                hints.and_then(|h| h.get(&item.key).map(String::as_str));
                            cards_row = cards_row.push(grid_card(
                                ui,
                                pane_id,
                                ItemCard {
                                    item,
                                    section_kind: section.kind,
                                    selected: is_selected,
                                    cover_handle,
                                    hint_label,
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
                            let hint_label =
                                hints.and_then(|h| h.get(&item.key).map(String::as_str));
                            content = content.push(list_row(
                                ui,
                                pane_id,
                                ItemCard {
                                    item,
                                    section_kind: section.kind,
                                    selected: is_selected,
                                    cover_handle,
                                    hint_label,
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
        let grid_row_w =
            cols as f32 * library.card_width + cols.saturating_sub(1) as f32 * LIBRARY_CARD_GAP;
        let horiz_pad = if library.view_mode == LibraryViewMode::Grid {
            SPACING_LG + ((inner_w - grid_row_w).max(0.0) * 0.5).floor()
        } else {
            SPACING_LG
        };
        let shifted = super::clip_layer_offset(content._boxed(), offset_y);
        container(shifted)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding([0.0, horiz_pad])
            .clip(true)
            ._boxed()
    };

    let root_column = column![body].width(Length::Fill).height(Length::Fill);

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
        hint_label,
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

    let well: Element<'a, M> = if let Some(hint) = hint_label {
        let badge_layer = container(hint_badge(ui, hint, hairline))
            .width(Length::Fill)
            .height(Length::Fixed(cover_h))
            .padding(SPACING_XS)
            .align_x(Horizontal::Left)
            .align_y(Vertical::Top);
        stack([cover_el, badge_layer._boxed()])
            .width(Length::Fill)
            .height(Length::Fixed(cover_h))
            ._boxed()
    } else if item.progress > 0.001 {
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
        hint_label,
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

    let show_vol = inner_w >= 380.0;
    let sub_adv = ui.char_advance(ui.sizes.chrome).max(1.0);
    let vol_w = (sub_adv * 10.0).ceil().max(88.0);
    let fmt_w = (sub_adv * 16.0).ceil().max(132.0);
    let col_gap = SPACING_MD;
    let reserved_w = if show_vol {
        vol_w + fmt_w + col_gap + 64.0
    } else {
        fmt_w + 56.0
    };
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

    let vol_chars = ((vol_w - 6.0) / sub_adv).floor().max(6.0) as usize;
    let fmt_chars = ((fmt_w - 6.0) / sub_adv).floor().max(8.0) as usize;
    let volume_text = super::truncate_ellipsis(&item.list_volume_column(section_kind), vol_chars);
    let format_progress =
        super::truncate_ellipsis(&item.list_format_progress(format_priority), fmt_chars);

    let mut main_row = row![
        strip,
        space::horizontal().width(Length::Fixed(SPACING_SM)),
        mini_cover,
        space::horizontal().width(Length::Fixed(SPACING_MD)),
    ];
    if let Some(hint) = hint_label {
        main_row = main_row.push(hint_badge(ui, hint, hairline)).push(
            space::horizontal()
                .width(Length::Fixed(SPACING_SM))
                ._boxed(),
        );
    }
    main_row = main_row.push(title_block._boxed());
    if show_vol {
        main_row = main_row
            .push(
                container(
                    text(volume_text)
                        .font(font)
                        .size(ui.sizes.chrome)
                        .color(secondary_foreground)
                        .wrapping(text::Wrapping::None),
                )
                .width(Length::Fixed(vol_w))
                .align_x(Horizontal::Right)
                .clip(true)
                ._boxed(),
            )
            .push(space::horizontal().width(Length::Fixed(col_gap))._boxed());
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
            .width(Length::Fixed(fmt_w))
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

fn hint_badge<'a, M: 'a>(ui: &UiTheme, hint: &str, hairline: f32) -> Element<'a, M> {
    let badge_bg = to_iced_color(ui.palette.base0a);
    let badge_fg = to_iced_color(ui.palette.base00);
    container(
        text(hint.to_ascii_uppercase())
            .font(ui.bold_font())
            .size(ui.sizes.picker_marginalia())
            .color(badge_fg)
            .wrapping(text::Wrapping::None),
    )
    .padding([1.0, 5.0])
    .style(move |_| container::Style {
        background: Some(Background::Color(badge_bg)),
        border: sharp_border(badge_fg, hairline),
        ..Default::default()
    })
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
    let line2 = super::truncate_preserve_suffix(&rest, max_per_line);
    (line1, line2)
}
