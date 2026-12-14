use std::collections::HashMap;

use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, image as iced_image, mouse_area, row, space, stack, text};
use iced::{Background, ContentFit, Element, Length, Padding};

use leaf_core::config::LibraryViewMode;
use leaf_core::library::{
    LIBRARY_CARD_GAP, LIBRARY_CARD_META_H, LIBRARY_LIST_ROW_H, LIBRARY_SECTION_HEADER_H,
    LibraryItem, LibrarySection, LibraryState,
};
use leaf_core::pane::PaneId;

use crate::theme::{SPACING_MD, UiTheme, sharp_border, to_iced};

#[allow(clippy::too_many_arguments)]
pub fn library_pane_view<'a, M: Clone + 'a>(
    ui: &UiTheme,
    pane_id: PaneId,
    lib: &LibraryState,
    pane_size: (f32, f32),
    format_priority: &[String],
    covers: &HashMap<String, iced_image::Handle>,
    on_click_item: impl Fn(PaneId, String) -> M + Copy + 'a,
    on_focus_pane: M,
) -> Element<'a, M> {
    let p = &ui.palette;
    let hairline = ui.hairline();
    let font = ui.font();
    let font_bold = ui.font_bold();
    let bg_void = to_iced(p.base00);
    let surface = to_iced(p.base01);
    let sel_bg = to_iced(p.base02);
    let divider_col = to_iced(p.base03);
    let accent = to_iced(p.base0d);
    let primary_fg = to_iced(p.base05);
    let active_fg = to_iced(p.base06);
    let secondary_fg = to_iced(p.base04);
    let muted_fg = to_iced(p.base0f);

    let (pane_w, pane_h) = pane_size;
    let filter_bar_h = if lib.filter_editing { 28.0 } else { 0.0 };
    let body_h = (pane_h - filter_bar_h).max(80.0);
    let inner_w = (pane_w - 24.0).max(160.0);
    let cols = lib.cols_for_width(pane_w);
    let selected_key = lib.selected_key.as_deref();

    let body: Element<'a, M> = if lib.loading && lib.all_items.is_empty() {
        container(
            text("Loading library…")
                .font(font)
                .size(13.0)
                .color(secondary_fg),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into()
    } else if lib.visible_sections.is_empty() {
        let empty_msg = if !lib.filter_query.is_empty() {
            "No matching books — press Esc to clear filter"
        } else {
            "No books yet — set [calibre].library_path in config.toml or open a document"
        };
        container(text(empty_msg).font(font).size(12.5).color(secondary_fg))
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into()
    } else {
        let mut content = column![].width(Length::Fill);
        let mut y_cursor = 8.0_f32;
        let vis_top = lib.scroll_y;
        let vis_bot = lib.scroll_y + body_h;
        let mut top_spacer_needed = true;

        let adv12 = ui.char_advance(12.0);
        let adv13 = ui.char_advance(13.0);

        for sec in &lib.visible_sections {
            if sec.items.is_empty() {
                continue;
            }
            let header_top = y_cursor;
            let header_bot = y_cursor + LIBRARY_SECTION_HEADER_H;
            y_cursor = header_bot;
            if lib.view_mode == LibraryViewMode::Grid {
                y_cursor += 8.0;
            }

            if header_bot > vis_top && header_top < vis_bot {
                if top_spacer_needed {
                    let gap = (header_top - vis_top).max(0.0);
                    if gap > 0.5 {
                        content = content.push(space::vertical().height(Length::Fixed(gap)));
                    }
                    top_spacer_needed = false;
                }
                content = content.push(section_header(
                    ui,
                    sec,
                    primary_fg,
                    secondary_fg,
                    divider_col,
                    hairline,
                ));
                if lib.view_mode == LibraryViewMode::Grid {
                    content = content.push(space::vertical().height(Length::Fixed(8.0)));
                }
            }

            let row_h = match lib.view_mode {
                LibraryViewMode::Grid => lib.grid_card_height() + LIBRARY_CARD_GAP,
                LibraryViewMode::List => LIBRARY_LIST_ROW_H,
            };

            for chunk in sec.items.chunks(cols) {
                let row_top = y_cursor;
                let row_bot = y_cursor + row_h;
                y_cursor = row_bot;
                if row_bot <= vis_top || row_top >= vis_bot {
                    continue;
                }
                if top_spacer_needed {
                    let gap = (row_top - vis_top).max(0.0);
                    if gap > 0.5 {
                        content = content.push(space::vertical().height(Length::Fixed(gap)));
                    }
                    top_spacer_needed = false;
                }

                match lib.view_mode {
                    LibraryViewMode::Grid => {
                        let card_w = lib.card_width;
                        let cover_h = lib.card_cover_height();
                        let mut cards_row = row![].spacing(LIBRARY_CARD_GAP);
                        for &item_idx in chunk {
                            let item = &lib.all_items[item_idx];
                            let is_sel = selected_key == Some(item.key.as_str());
                            let cover_handle = covers.get(&item.key).cloned();
                            cards_row = cards_row.push(grid_card(
                                ui,
                                pane_id,
                                item,
                                sec.kind,
                                card_w,
                                cover_h,
                                is_sel,
                                format_priority,
                                cover_handle,
                                adv12,
                                on_click_item,
                            ));
                        }
                        content = content
                            .push(cards_row)
                            .push(space::vertical().height(Length::Fixed(LIBRARY_CARD_GAP)));
                    }
                    LibraryViewMode::List => {
                        for &item_idx in chunk {
                            let item = &lib.all_items[item_idx];
                            let is_sel = selected_key == Some(item.key.as_str());
                            let cover_handle = covers.get(&item.key).cloned();
                            content = content.push(list_row(
                                ui,
                                pane_id,
                                item,
                                sec.kind,
                                inner_w,
                                is_sel,
                                format_priority,
                                cover_handle,
                                adv13,
                                sel_bg,
                                accent,
                                divider_col,
                                primary_fg,
                                active_fg,
                                secondary_fg,
                                muted_fg,
                                hairline,
                                on_click_item,
                            ));
                        }
                    }
                }
            }
            y_cursor += 10.0;
            if !top_spacer_needed && y_cursor < vis_bot {
                content = content.push(space::vertical().height(Length::Fixed(10.0)));
            }
        }

        container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding([0.0, 12.0])
            .clip(true)
            .into()
    };

    let mut root_col = column![body].width(Length::Fill).height(Length::Fill);

    if lib.filter_editing {
        let prompt_line = format!("/ {}_", lib.filter_query);
        let match_cnt = format!("{} matches", lib.total_visible_items());
        let filter_bar = container(
            row![
                text(prompt_line)
                    .font(font)
                    .size(12.5)
                    .color(active_fg)
                    .wrapping(text::Wrapping::None),
                space::horizontal().width(Length::Fill),
                text(match_cnt)
                    .font(font)
                    .size(11.0)
                    .color(secondary_fg)
                    .wrapping(text::Wrapping::None),
            ]
            .align_y(Vertical::Center),
        )
        .width(Length::Fill)
        .height(Length::Fixed(28.0))
        .padding([0.0, SPACING_MD])
        .align_y(Vertical::Center)
        .style(move |_| container::Style {
            background: Some(Background::Color(surface)),
            border: sharp_border(accent, hairline),
            ..Default::default()
        });
        root_col = root_col.push(filter_bar);
    }

    let _ = font_bold;
    mouse_area(
        container(root_col)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                background: Some(Background::Color(bg_void)),
                ..Default::default()
            }),
    )
    .on_press(on_focus_pane)
    .into()
}

fn section_header<'a, M: 'a>(
    ui: &UiTheme,
    sec: &LibrarySection,
    primary_fg: iced::Color,
    secondary_fg: iced::Color,
    divider_col: iced::Color,
    hairline: f32,
) -> Element<'a, M> {
    let font_bold = ui.font_bold();
    let font = ui.font();
    let count_str = format!("{}", sec.items.len());
    let header_row = row![
        text(sec.name.clone())
            .font(font_bold)
            .size(12.0)
            .color(primary_fg)
            .wrapping(text::Wrapping::None),
        space::horizontal().width(Length::Fill),
        text(count_str)
            .font(font)
            .size(11.0)
            .color(secondary_fg)
            .wrapping(text::Wrapping::None),
    ]
    .width(Length::Fill)
    .height(Length::Fixed(LIBRARY_SECTION_HEADER_H - hairline))
    .align_y(Vertical::Center);

    let rule = container(space::horizontal().height(Length::Fixed(hairline)))
        .width(Length::Fill)
        .height(Length::Fixed(hairline))
        .style(move |_| container::Style {
            background: Some(Background::Color(divider_col)),
            ..Default::default()
        });

    column![header_row, rule]
        .width(Length::Fill)
        .height(Length::Fixed(LIBRARY_SECTION_HEADER_H))
        .into()
}

#[allow(clippy::too_many_arguments)]
fn grid_card<'a, M: Clone + 'a>(
    ui: &UiTheme,
    pane_id: PaneId,
    item: &LibraryItem,
    sec_kind: leaf_core::library::SectionKind,
    card_w: f32,
    cover_h: f32,
    selected: bool,
    format_priority: &[String],
    cover_handle: Option<iced_image::Handle>,
    adv12: f32,
    on_click_item: impl Fn(PaneId, String) -> M + Copy + 'a,
) -> Element<'a, M> {
    let p = &ui.palette;
    let hairline = ui.hairline();
    let font = ui.font();
    let border_col = to_iced(if selected { p.base0d } else { p.base03 });
    let well_bg = iced::Color::from_rgb8(0x0f, 0x0f, 0x0f);
    let placeholder_bg = to_iced(p.base01);
    let footer_bg = to_iced(if selected { p.base02 } else { p.base01 });
    let accent = to_iced(p.base0d);
    let track_bg = to_iced(p.base02);

    let title_col = to_iced(if item.is_missing() {
        p.base0f
    } else if selected {
        p.base06
    } else {
        p.base05
    });
    let sub_col = to_iced(if item.is_missing() {
        p.base0f
    } else if selected {
        p.base0d
    } else {
        p.base04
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
        .style(move |_| container::Style {
            background: Some(Background::Color(well_bg)),
            ..Default::default()
        })
        .into()
    } else {
        container(
            text(item.primary_format_str(format_priority))
                .font(font)
                .size(11.0)
                .color(to_iced(p.base0f))
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(placeholder_bg)),
            ..Default::default()
        })
        .into()
    };

    let well: Element<'a, M> = if item.progress > 0.001 {
        let fill_w = ((card_w - hairline * 2.0) * item.progress.clamp(0.0, 1.0)).round();
        let prog_strip = container(
            row![
                container(space::horizontal().height(Length::Fixed(2.0)))
                    .width(Length::Fixed(fill_w.max(2.0)))
                    .height(Length::Fixed(2.0))
                    .style(move |_| container::Style {
                        background: Some(Background::Color(accent)),
                        ..Default::default()
                    }),
                container(space::horizontal().height(Length::Fixed(2.0)))
                    .width(Length::Fill)
                    .height(Length::Fixed(2.0))
                    .style(move |_| container::Style {
                        background: Some(Background::Color(track_bg)),
                        ..Default::default()
                    }),
            ]
            .width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(cover_h))
        .align_y(Vertical::Bottom);

        stack([cover_el, prog_strip.into()])
            .width(Length::Fill)
            .height(Length::Fixed(cover_h))
            .into()
    } else {
        container(cover_el)
            .width(Length::Fill)
            .height(Length::Fixed(cover_h))
            .into()
    };

    let chars_per_line = ((card_w - 14.0) / adv12).floor().max(8.0) as usize;
    let (line1, line2) = wrap_two_lines(item.title(), chars_per_line);
    let sub = truncate_ellipsis(
        &item.grid_subtitle(sec_kind, format_priority),
        chars_per_line + 2,
    );

    let meta = container(
        column![
            text(line1)
                .font(font)
                .size(12.0)
                .color(title_col)
                .wrapping(text::Wrapping::None),
            text(line2)
                .font(font)
                .size(12.0)
                .color(title_col)
                .wrapping(text::Wrapping::None),
            text(sub)
                .font(font)
                .size(11.0)
                .color(sub_col)
                .wrapping(text::Wrapping::None),
        ]
        .spacing(1.5),
    )
    .width(Length::Fill)
    .height(Length::Fixed(LIBRARY_CARD_META_H))
    .padding(Padding::from([5.0, 6.0]))
    .style(move |_| container::Style {
        background: Some(Background::Color(footer_bg)),
        ..Default::default()
    });

    let card = container(column![well, meta].width(Length::Fill))
        .width(Length::Fixed(card_w))
        .height(Length::Fixed(cover_h + LIBRARY_CARD_META_H))
        .clip(true)
        .style(move |_| container::Style {
            border: sharp_border(border_col, hairline),
            ..Default::default()
        });

    mouse_area(card)
        .on_press(on_click_item(pane_id, item.key.clone()))
        .into()
}

#[allow(clippy::too_many_arguments)]
fn list_row<'a, M: Clone + 'a>(
    ui: &UiTheme,
    pane_id: PaneId,
    item: &LibraryItem,
    sec_kind: leaf_core::library::SectionKind,
    inner_w: f32,
    selected: bool,
    format_priority: &[String],
    cover_handle: Option<iced_image::Handle>,
    adv13: f32,
    sel_bg: iced::Color,
    accent: iced::Color,
    divider_col: iced::Color,
    primary_fg: iced::Color,
    active_fg: iced::Color,
    secondary_fg: iced::Color,
    muted_fg: iced::Color,
    hairline: f32,
    on_click_item: impl Fn(PaneId, String) -> M + Copy + 'a,
) -> Element<'a, M> {
    let font = ui.font();
    let placeholder_bg = to_iced(ui.palette.base01);
    let strip_col = if selected {
        accent
    } else {
        iced::Color::TRANSPARENT
    };
    let strip = container(space::vertical().width(Length::Fixed(3.0)))
        .width(Length::Fixed(3.0))
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(strip_col)),
            ..Default::default()
        });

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
        .into()
    } else {
        container(space::horizontal().width(Length::Fixed(26.0)))
            .width(Length::Fixed(26.0))
            .height(Length::Fixed(38.0))
            .style(move |_| container::Style {
                background: Some(Background::Color(placeholder_bg)),
                ..Default::default()
            })
            .into()
    };

    let title_budget = ((inner_w - 230.0) / adv13).floor().max(12.0) as usize;
    let title_col = if item.is_missing() {
        muted_fg
    } else if selected {
        active_fg
    } else {
        primary_fg
    };
    let auth_col = if item.is_missing() {
        muted_fg
    } else {
        secondary_fg
    };

    let title_block = column![
        text(truncate_ellipsis(item.title(), title_budget))
            .font(font)
            .size(13.0)
            .color(title_col)
            .wrapping(text::Wrapping::None),
        text(truncate_ellipsis(&item.authors_display(), title_budget + 4))
            .font(font)
            .size(11.0)
            .color(auth_col)
            .wrapping(text::Wrapping::None),
    ]
    .width(Length::Fill)
    .spacing(1.0);

    let vol_str = item.list_volume_col(sec_kind);
    let fmt_prog = item.list_format_progress(format_priority);

    let main_row = row![
        strip,
        space::horizontal().width(Length::Fixed(8.0)),
        mini_cover,
        space::horizontal().width(Length::Fixed(10.0)),
        title_block,
        container(
            text(vol_str)
                .font(font)
                .size(11.0)
                .color(secondary_fg)
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fixed(80.0))
        .align_x(Horizontal::Right),
        container(
            text(fmt_prog)
                .font(font)
                .size(11.0)
                .color(if item.is_missing() {
                    muted_fg
                } else {
                    secondary_fg
                })
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fixed(90.0))
        .align_x(Horizontal::Right),
        space::horizontal().width(Length::Fixed(8.0)),
    ]
    .width(Length::Fill)
    .height(Length::Fixed(LIBRARY_LIST_ROW_H - hairline))
    .align_y(Vertical::Center);

    let row_bg = container(main_row)
        .width(Length::Fill)
        .height(Length::Fixed(LIBRARY_LIST_ROW_H - hairline))
        .style(move |_| container::Style {
            background: selected.then_some(Background::Color(sel_bg)),
            ..Default::default()
        });

    let div = container(space::horizontal().height(Length::Fixed(hairline)))
        .width(Length::Fill)
        .height(Length::Fixed(hairline))
        .style(move |_| container::Style {
            background: Some(Background::Color(divider_col)),
            ..Default::default()
        });

    mouse_area(
        column![row_bg, div]
            .width(Length::Fill)
            .height(Length::Fixed(LIBRARY_LIST_ROW_H)),
    )
    .on_press(on_click_item(pane_id, item.key.clone()))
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
    let line2 = truncate_ellipsis(&rest, max_per_line);
    (line1, line2)
}
