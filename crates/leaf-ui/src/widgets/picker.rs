use iced::advanced::Shell;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{self, Tree, Widget};
use iced::alignment::{Horizontal, Vertical};
use iced::keyboard::{self, Key, key::Named};
use iced::mouse;
use iced::widget::{column, container, mouse_area, rich_text, row, space, span, text, text_input};
use iced::{Background, Element, Event, Length, Rectangle, Size};

use std::collections::BTreeMap;

use leaf_core::config::BindingValue;
use leaf_core::picker::{PickerCandidate, PickerState};

use crate::theme::{SPACING_MD, UiTheme, sharp_border, to_iced};

pub const PICKER_INPUT_ID: &str = "leaf-picker-input";

struct InterceptedInput<'a, M> {
    inner: Element<'a, M>,
    ime_preedit: bool,
    on_control: fn(PickerControlKey) -> M,
    picker_bindings: &'a BTreeMap<String, BindingValue>,
}

impl<'a, M: 'a> widget::Meta for InterceptedInput<'a, M> {}

impl<'a, M: 'a> Widget<M, iced::Theme, iced::Renderer> for InterceptedInput<'a, M> {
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
        style: &iced::advanced::renderer::Style,
        layout: Layout,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.inner.draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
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
        self.inner
            .operate(&mut tree.children[0], layout, viewport, renderer, operation);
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
        if !self.ime_preedit
            && let Event::Keyboard(keyboard::Event::KeyPressed {
                modified_key,
                modifiers,
                repeat,
                ..
            }) = event
            && let Some(ctrl) =
                match_picker_control_key(modified_key, *modifiers, self.picker_bindings)
        {
            // Held Enter/Esc must not re-commit a freshly opened picker
            // (or unwind two tiers) on autorepeat. Navigation repeats
            // (C-n/C-p/arrows) and text typing still flow through.
            if *repeat && matches!(ctrl, PickerControlKey::Enter { .. } | PickerControlKey::Esc) {
                shell.capture_event();
                return;
            }
            shell.publish((self.on_control)(ctrl));
            shell.capture_event();
            return;
        }
        self.inner.update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.inner
            .mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }
}

impl<'a, M: 'a> From<InterceptedInput<'a, M>> for Element<'a, M> {
    fn from(w: InterceptedInput<'a, M>) -> Self {
        w._boxed()
    }
}

#[derive(Debug, Clone)]
pub enum PickerControlKey {
    Esc,
    Enter { secondary: bool },
    Tab,
    Up,
    Down,
    ClearLine,
    DeleteWord,
}

/// Canonical picker token for a key event, mirroring
/// `leaf_core::keymap::canonicalize_key` forms for the keys the
/// picker cares about (`C-n`, `S-TAB`, `C-SPC`, named keys…).
fn picker_key_token(key: &Key, modifiers: keyboard::Modifiers) -> Option<String> {
    let named = match key {
        Key::Named(named) => Some(match named {
            Named::Escape => "ESC",
            Named::Enter => "RET",
            Named::Tab => "TAB",
            Named::Space => "SPC",
            Named::ArrowUp => "Up",
            Named::ArrowDown => "Down",
            Named::PageUp => "PageUp",
            Named::PageDown => "PageDown",
            Named::Home => "Home",
            Named::End => "End",
            _ => return None,
        }),
        Key::Character(_) => None,
        _ => return None,
    };
    let mut tok = String::new();
    if modifiers.control() {
        tok.push_str("C-");
    }
    // Shift is preserved for named keys and alongside Ctrl (canonical
    // forms like `S-TAB`, `C-S-RET`); for plain characters the shift
    // is already embodied in the delivered char.
    if modifiers.shift() && (modifiers.control() || named.is_some()) {
        tok.push_str("S-");
    }
    match key {
        Key::Named(_) => {
            tok.push_str(named.expect("named token computed"));
            Some(tok)
        }
        Key::Character(s) => {
            if s == " " {
                tok.push_str("SPC");
            } else {
                tok.push_str(&s.to_ascii_lowercase());
            }
            Some(tok)
        }
        _ => None,
    }
}

fn picker_action_name(bindings: &BTreeMap<String, BindingValue>, token: &str) -> Option<String> {
    match bindings.get(token)? {
        BindingValue::Command(name) => Some(name.clone()),
        BindingValue::Detailed { cmd, .. } => cmd.clone(),
        BindingValue::Chain(_) => None,
    }
}

pub fn match_picker_control_key(
    key: &Key,
    modifiers: keyboard::Modifiers,
    bindings: &BTreeMap<String, BindingValue>,
) -> Option<PickerControlKey> {
    // Configured bindings first ([keymap.picker]); unmapped tokens
    // keep the built-in behavior below.
    if let Some(token) = picker_key_token(key, modifiers)
        && let Some(action) = picker_action_name(bindings, &token)
    {
        return match action.as_str() {
            "cancel" => Some(PickerControlKey::Esc),
            "confirm" => Some(PickerControlKey::Enter { secondary: false }),
            "confirm-split" => Some(PickerControlKey::Enter { secondary: true }),
            "next" => Some(PickerControlKey::Down),
            "prev" => Some(PickerControlKey::Up),
            "tab" => Some(PickerControlKey::Tab),
            "clear-line" => Some(PickerControlKey::ClearLine),
            "delete-word" => Some(PickerControlKey::DeleteWord),
            _ => None,
        };
    }
    // Alt/Super-modified keys belong to the text input, not the picker.
    if modifiers.alt() || modifiers.logo() {
        return None;
    }
    match key {
        Key::Named(Named::Escape) => Some(PickerControlKey::Esc),
        Key::Named(Named::Enter) => Some(PickerControlKey::Enter {
            secondary: modifiers.shift() || modifiers.control(),
        }),
        Key::Named(Named::Tab) => {
            if modifiers.shift() {
                Some(PickerControlKey::Up)
            } else {
                Some(PickerControlKey::Tab)
            }
        }
        Key::Named(Named::ArrowUp) => Some(PickerControlKey::Up),
        Key::Named(Named::ArrowDown) => Some(PickerControlKey::Down),
        Key::Named(Named::Space) if modifiers.control() => {
            Some(PickerControlKey::Enter { secondary: true })
        }
        Key::Character(s) if modifiers.control() => match s.to_ascii_lowercase().as_str() {
            "n" => Some(PickerControlKey::Down),
            "p" => Some(PickerControlKey::Up),
            "u" => Some(PickerControlKey::ClearLine),
            "w" => Some(PickerControlKey::DeleteWord),
            " " => Some(PickerControlKey::Enter { secondary: true }),
            _ => None,
        },
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn picker_modal<'a, M: Clone + 'a>(
    theme: &UiTheme,
    picker: &'a PickerState,
    picker_bindings: &'a BTreeMap<String, BindingValue>,
    max_card_width: f32,
    window_width: f32,
    ime_preedit: bool,
    on_query: fn(String) -> M,
    on_control: fn(PickerControlKey) -> M,
    on_backdrop_click: M,
    on_card_click: M,
    on_select_row: fn(usize) -> M,
    on_hover_row: fn(usize) -> M,
) -> Element<'a, M> {
    let p = &theme.palette;
    let hairline = theme.hairline();
    let card_w = (window_width - 32.0).clamp(0.0, max_card_width.max(320.0));
    let font = theme.font();
    let font_bold = theme.font_bold();
    let row_h = theme.picker_row_height();

    let bg = to_iced(p.base01);
    let active_bg = to_iced(p.base02);
    let border_col = to_iced(p.border_strong);
    let divider_col = to_iced(p.base03);
    let prompt_col = to_iced(p.base06);
    let prefix_col = to_iced(p.base0d);
    let label_col = to_iced(p.base05);
    let match_col = to_iced(p.base0d);
    let marg_col = to_iced(p.base0f);
    let meta_col = to_iced(p.base04);

    let count_str = if let Some(note) = &picker.header_note {
        format!("{note} · {}", picker.candidates.len())
    } else {
        format!("{}", picker.candidates.len())
    };
    let header_row = row![
        text(picker.source.title())
            .font(font_bold)
            .size(theme.sizes.picker_marginalia)
            .color(meta_col)
            .wrapping(text::Wrapping::None),
        space::horizontal().width(Length::Fill),
        container(
            text(count_str)
                .font(font)
                .size(theme.sizes.picker_marginalia)
                .color(marg_col)
                .wrapping(text::Wrapping::None)
        )
        .align_x(Horizontal::Right),
    ]
    .padding([6.0, SPACING_MD])
    .align_y(Vertical::Center);

    let input = text_input(picker.source.query_placeholder(), &picker.query)
        .id(PICKER_INPUT_ID)
        .on_input(on_query)
        .font(font)
        .size(theme.sizes.picker_prompt)
        .padding([4.0, 4.0])
        .width(Length::Fill)
        .style(move |_, _| text_input::Style {
            background: Background::Color(bg),
            border: sharp_border(bg, 0.0),
            placeholder: marg_col,
            value: prompt_col,
            selection: active_bg,
        });

    let intercepted_input: Element<'a, M> = InterceptedInput {
        inner: input._boxed(),
        ime_preedit,
        on_control,
        picker_bindings,
    }
    ._boxed();

    let prompt_row = row![
        text(picker.source.prompt_prefix())
            .font(font_bold)
            .size(theme.sizes.picker_prompt)
            .color(prefix_col),
        intercepted_input,
    ]
    .spacing(4.0)
    .padding([4.0, SPACING_MD])
    .align_y(Vertical::Center);

    let prompt_divider = super::hairline_h(divider_col, hairline);

    let (start_idx, visible) = picker.visible_slice();
    let mut list_col = column![].width(Length::Fill);

    if visible.is_empty() {
        list_col = list_col.push(
            container(
                text(picker.source.empty_text(!picker.query.is_empty()))
                    .font(font)
                    .size(theme.sizes.picker_label)
                    .color(marg_col)
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Fill)
            .height(Length::Fixed(row_h))
            .padding([0.0, SPACING_MD])
            .align_y(Vertical::Center)
            ._boxed(),
        );
    } else {
        let marg_adv = theme.char_advance(theme.sizes.picker_marginalia);
        let lbl_adv = theme.char_advance(theme.sizes.picker_label);
        let row_inner_w = (card_w - SPACING_MD * 2.0).max(80.0);

        // Compute uniform right-aligned marginalia width if numeric page labels exist so column numbers align cleanly.
        let max_marg_px = visible
            .iter()
            .map(|c| c.marginalia.chars().count() as f32 * marg_adv + 8.0)
            .fold(0.0f32, f32::max)
            .min(row_inner_w * 0.40);

        for (rel_idx, cand) in visible.iter().enumerate() {
            let abs_idx = start_idx + rel_idx;
            let is_selected = abs_idx == picker.selected;
            let row_bg = if is_selected { active_bg } else { bg };
            let marg_w = if cand.marginalia.is_empty() {
                0.0
            } else {
                max_marg_px.max(48.0).min(row_inner_w * 0.40)
            };
            let gap = if marg_w > 0.0 { 10.0 } else { 0.0 };
            let primary_avail_px = (row_inner_w - marg_w - gap).max(40.0);
            let max_primary_chars = (primary_avail_px / lbl_adv).floor().max(6.0) as usize;

            let primary_el =
                render_highlighted_label(theme, cand, max_primary_chars, label_col, match_col);
            let primary_box = container(primary_el)
                .width(Length::Fill)
                .clip(true)
                .align_y(Vertical::Center);

            let mut row_items = row![primary_box._boxed()].align_y(Vertical::Center);

            if !cand.marginalia.is_empty() {
                let m_color = if is_selected { meta_col } else { marg_col };
                let max_m = ((marg_w - 4.0).max(20.0) / marg_adv).floor().max(4.0) as usize;
                // Head-truncate (keep the start, ellipsis at the end): showing
                // only the tail made long descriptions unreadable ("…n in
                // Library grid or list", or a single trailing char).
                let m_text = super::truncate_ellipsis(&cand.marginalia, max_m);
                row_items = row_items.push(space::horizontal().width(Length::Fixed(gap))._boxed());
                row_items = row_items.push(
                    container(
                        text(m_text)
                            .font(font)
                            .size(theme.sizes.picker_marginalia)
                            .color(m_color)
                            .wrapping(text::Wrapping::None),
                    )
                    .width(Length::Fixed(marg_w))
                    .align_x(Horizontal::Right)
                    .align_y(Vertical::Center)
                    ._boxed(),
                );
            }

            let row_container = container(row_items)
                .width(Length::Fill)
                .height(Length::Fixed(row_h))
                .padding([0.0, SPACING_MD])
                .align_y(Vertical::Center)
                .style(move |_| container::Style {
                    background: Some(Background::Color(row_bg)),
                    ..Default::default()
                });

            list_col = list_col.push(
                mouse_area(row_container)
                    .on_enter(on_hover_row(abs_idx))
                    .on_press(on_select_row(abs_idx))
                    ._boxed(),
            );
        }
    }

    let card_body =
        column![header_row, prompt_row, prompt_divider, list_col].width(Length::Fixed(card_w));

    let card = mouse_area(
        container(card_body)
            .width(Length::Fixed(card_w))
            .style(move |_| container::Style {
                background: Some(Background::Color(bg)),
                border: sharp_border(border_col, hairline),
                ..Default::default()
            }),
    )
    .on_press(on_card_click);

    let modal_shell = container(
        column![
            space::vertical().height(Length::Fixed(theme.header_height() + 30.0)),
            card,
            space::vertical().height(Length::Fill),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Horizontal::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill);

    mouse_area(modal_shell).on_press(on_backdrop_click)._boxed()
}

fn render_highlighted_label<'a, M: 'a>(
    theme: &UiTheme,
    cand: &PickerCandidate,
    max_chars: usize,
    base_color: iced::Color,
    hit_color: iced::Color,
) -> Element<'a, M> {
    let font = theme.font();
    let font_bold = theme.font_bold();
    let font_size = theme.sizes.picker_label;

    if cand.match_indices.is_empty() {
        let s = super::truncate_ellipsis(&cand.primary, max_chars);
        return text(s)
            .font(font)
            .size(font_size)
            .color(base_color)
            .wrapping(text::Wrapping::None)
            ._boxed();
    }

    let truncated = super::truncate_ellipsis(&cand.primary, max_chars);
    let max_hit_idx = if truncated.len() == cand.primary.len() {
        usize::MAX
    } else {
        max_chars.saturating_sub(1)
    };

    let mut spans: Vec<iced::advanced::text::Span<'_, ()>> = Vec::new();
    let mut cur_buf = String::new();
    let mut cur_hit = false;
    let mut m_pos = 0usize;
    let matches = &cand.match_indices;

    for (idx, ch) in truncated.chars().enumerate() {
        while m_pos < matches.len() && (matches[m_pos] as usize) < idx {
            m_pos += 1;
        }
        let is_hit = idx < max_hit_idx && m_pos < matches.len() && (matches[m_pos] as usize) == idx;
        if idx > 0 && is_hit != cur_hit && !cur_buf.is_empty() {
            let color = if cur_hit { hit_color } else { base_color };
            let f = if cur_hit { font_bold } else { font };
            spans.push(span(std::mem::take(&mut cur_buf)).color(color).font(f));
        }
        cur_hit = is_hit;
        cur_buf.push(ch);
    }
    if !cur_buf.is_empty() {
        let color = if cur_hit { hit_color } else { base_color };
        let f = if cur_hit { font_bold } else { font };
        spans.push(span(cur_buf).color(color).font(f));
    }

    rich_text(spans)
        .size(font_size)
        .wrapping(text::Wrapping::None)
        ._boxed()
}
