use iced::advanced::Shell;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::Renderer as _;
use iced::advanced::text::Renderer as _;
use iced::advanced::widget::{self, Tree, Widget};
use iced::alignment::{Horizontal, Vertical};
use iced::keyboard::{self, Key, key::Named};
use iced::mouse;
use iced::widget::{column, container, mouse_area, rich_text, row, space, span, text, text_input};
use iced::{Background, Element, Event, Length, Rectangle, Size};

use std::collections::BTreeMap;

use leaf_core::command::CommandInvocation;
use leaf_core::config::BindingValue;
use leaf_core::picker::{PickerCandidate, PickerState};

use super::{sharp_card_style, solid_fill};
use crate::theme::{SPACING_MD, SPACING_SM, SPACING_XS, UiTheme, sharp_border, to_iced_color};

/// Two alternating TextInput ids, keyed by `PickerState::query_generation`
/// parity. Programmatic query changes (clear-line, delete-word, boot
/// injection) bump the generation; swapping ids recreates the widget
/// state so iced re-syncs the displayed text — with a stable id, iced's
/// cached layout never re-runs TextInput's value sync for externally
/// set queries and the input keeps showing stale/empty text.
pub const PICKER_INPUT_IDS: [&str; 2] = ["leaf-picker-input-a", "leaf-picker-input-b"];

pub fn picker_input_id(generation: u64) -> &'static str {
    PICKER_INPUT_IDS[(generation % 2) as usize]
}

struct InterceptedInput<'a, M> {
    inner: Element<'a, M>,
    ime_preedit: bool,
    on_command: fn(CommandInvocation) -> M,
    picker_bindings: &'a BTreeMap<String, BindingValue>,
    /// Engine query snapshot: the overlay renders THIS (single
    /// source of truth), because iced's TextInput does not
    /// re-shape externally-set values in this rev (overwrite()
    /// does not dirty the paragraph cache). The inner TextInput
    /// keeps editing/IME/focus duty with transparent text.
    query: String,
    generation: u64,
    placeholder: String,
    font: iced::Font,
    text_size: f32,
    char_advance: f32,
    text_color: iced::Color,
    placeholder_color: iced::Color,
    cursor_color: iced::Color,
}

impl<'a, M> widget::Meta for InterceptedInput<'a, M> {}

#[derive(Default)]
struct InterceptedState {
    cursor: usize,
    preedit: String,
    generation: u64,
}

impl<'a, M: 'a> Widget<M, iced::Theme, iced::Renderer> for InterceptedInput<'a, M> {
    fn size(&self) -> Size<Length> {
        self.inner.size()
    }

    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<InterceptedState>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(InterceptedState::default())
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
        self.draw_overlay(tree, renderer, layout, viewport);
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
            && let Some(command) =
                match_picker_command(modified_key, *modifiers, self.picker_bindings)
        {
            // Held Enter/Esc must not re-commit a freshly opened picker
            // (or unwind two tiers) on autorepeat. Navigation repeats
            // (C-n/C-p/arrows) and text typing still flow through.
            if *repeat && matches!(command.name.as_str(), "picker.confirm" | "picker.cancel") {
                shell.capture_event();
                return;
            }
            shell.publish((self.on_command)(command));
            shell.capture_event();
            return;
        }
        self.track_cursor(tree, event, layout, cursor);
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

impl<'a, M> InterceptedInput<'a, M> {
    /// Mirror the inner editor's cursor for overlay rendering.
    /// Generation changes (programmatic query sets) reset it to end.
    fn track_cursor(&self, tree: &mut Tree, event: &Event, layout: Layout, cursor: mouse::Cursor) {
        let state = tree.state.downcast_mut::<InterceptedState>();
        if state.generation != self.generation {
            state.generation = self.generation;
            state.cursor = self.query.chars().count();
            state.preedit.clear();
        }
        let query_chars = self.query.chars().count();
        match event {
            Event::Keyboard(keyboard::Event::KeyPressed {
                modified_key: Key::Character(text),
                modifiers,
                ..
            }) if !modifiers.control() && !modifiers.alt() && !modifiers.logo() => {
                state.cursor =
                    (state.cursor + text.chars().count()).min(query_chars + text.chars().count());
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                modified_key: Key::Named(named),
                ..
            }) => match named {
                Named::Backspace | Named::ArrowLeft => {
                    state.cursor = state.cursor.saturating_sub(1);
                }
                Named::ArrowRight => {
                    state.cursor = (state.cursor + 1).min(query_chars);
                }
                Named::Home => state.cursor = 0,
                Named::End => state.cursor = query_chars,
                _ => {}
            },
            Event::InputMethod(iced::advanced::input_method::Event::Commit(text)) => {
                state.cursor =
                    (state.cursor + text.chars().count()).min(query_chars + text.chars().count());
                state.preedit.clear();
            }
            Event::InputMethod(iced::advanced::input_method::Event::Preedit(text, _)) => {
                state.preedit.clone_from(text);
            }
            Event::InputMethod(iced::advanced::input_method::Event::Closed) => {
                state.preedit.clear();
            }
            Event::Mouse(mouse::Event::ButtonPressed(_)) => {
                // Position from the click x (monospace advance), so
                // the overlay cursor matches the editor's own
                // click-to-position instead of jumping to the end.
                if let Some(point) = cursor.position() {
                    let rel = point.x - (layout.bounds().x + SPACING_XS);
                    state.cursor = (rel / self.char_advance.max(1.0))
                        .round()
                        .clamp(0.0, query_chars as f32) as usize;
                } else {
                    state.cursor = query_chars;
                }
            }
            _ => {}
        }
    }

    fn draw_overlay(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        layout: Layout,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let state = tree.state.downcast_ref::<InterceptedState>();
        if state.generation != self.generation && !self.query.is_empty() {
            // No event since the programmatic change: cursor at end.
        }
        let text_x = bounds.x + SPACING_XS;
        let text_y = bounds.y + SPACING_XS;
        let avail_w = (bounds.width - SPACING_XS * 2.0).max(1.0);
        let clip = bounds.intersection(viewport).unwrap_or(bounds);
        let mk_text = |content: String| iced::advanced::text::Text {
            content,
            bounds: Size {
                width: avail_w,
                height: bounds.height,
            },
            size: iced::Pixels(self.text_size),
            line_height: iced::advanced::text::LineHeight::default(),
            font: self.font,
            align_x: Horizontal::Left.into(),
            align_y: Vertical::Top,
            shaping: iced::advanced::text::Shaping::Advanced,
            wrapping: iced::advanced::text::Wrapping::None,
            ellipsis: iced::advanced::text::Ellipsis::None,
            hint_factor: None,
        };
        let draw_cursor = |renderer: &mut iced::Renderer, x: f32| {
            renderer.fill_quad(
                iced::advanced::renderer::Quad {
                    bounds: Rectangle {
                        x,
                        y: text_y,
                        width: 1.0,
                        height: (bounds.height - SPACING_XS * 2.0).max(1.0),
                    },
                    border: iced::Border::default(),
                    shadow: iced::Shadow::default(),
                    snap: true,
                },
                self.cursor_color,
            );
        };
        if self.query.is_empty() && state.preedit.is_empty() {
            renderer.fill_text(
                mk_text(self.placeholder.clone()),
                iced::Point::new(text_x, text_y),
                self.placeholder_color,
                clip,
            );
            draw_cursor(renderer, text_x);
            return;
        }
        let query_chars = self.query.chars().count();
        let cursor = if state.generation == self.generation {
            state.cursor.min(query_chars)
        } else {
            query_chars
        };
        let before: String = self.query.chars().take(cursor).collect();
        let after: String = self.query.chars().skip(cursor).collect();
        let mut x = text_x;
        if !before.is_empty() {
            renderer.fill_text(
                mk_text(before),
                iced::Point::new(x, text_y),
                self.text_color,
                clip,
            );
            x += cursor as f32 * self.char_advance;
        }
        draw_cursor(renderer, x);
        if !state.preedit.is_empty() {
            renderer.fill_text(
                mk_text(state.preedit.clone()),
                iced::Point::new(x, text_y),
                self.placeholder_color,
                clip,
            );
            x += state.preedit.chars().count() as f32 * self.char_advance;
        }
        if !after.is_empty() {
            renderer.fill_text(
                mk_text(after),
                iced::Point::new(x, text_y),
                self.text_color,
                clip,
            );
        }
    }
}

impl<'a, M: 'a> From<InterceptedInput<'a, M>> for Element<'a, M> {
    fn from(w: InterceptedInput<'a, M>) -> Self {
        w._boxed()
    }
}

fn picker_command(name: &'static str) -> CommandInvocation {
    CommandInvocation::new(name)
}

fn picker_confirm(secondary: bool) -> CommandInvocation {
    if secondary {
        picker_command("picker.confirm").with_args(vec!["secondary".to_owned()])
    } else {
        picker_command("picker.confirm")
    }
}

/// Canonical picker token for a key event. Delegates to the one
/// token builder (`leaf_core::keymap::canonicalize_key_parts`) via
/// the shared raw-key conversion, so picker tokens and keymap
/// tokens can never drift apart again.
fn picker_key_token(key: &Key, modifiers: keyboard::Modifiers) -> Option<String> {
    let raw = crate::input::to_raw_key_input(key, modifiers, None, false);
    leaf_core::keymap::canonicalize_key_parts(&raw.key, &raw.modifiers)
}

fn picker_action_name(bindings: &BTreeMap<String, BindingValue>, token: &str) -> Option<String> {
    match bindings.get(token)? {
        BindingValue::Command(name) => Some(name.clone()),
        BindingValue::Detailed { cmd, .. } => cmd.clone(),
        BindingValue::Chain(_) => None,
    }
}

/// The picker action a key press maps to, as a registered command.
/// Configured bindings ([keymap.picker]) win; unmapped tokens keep
/// the built-in behavior below.
pub fn match_picker_command(
    key: &Key,
    modifiers: keyboard::Modifiers,
    bindings: &BTreeMap<String, BindingValue>,
) -> Option<CommandInvocation> {
    if let Some(token) = picker_key_token(key, modifiers)
        && let Some(action) = picker_action_name(bindings, &token)
    {
        return match action.as_str() {
            "cancel" => Some(picker_command("picker.cancel")),
            "confirm" => Some(picker_confirm(false)),
            "confirm-split" => Some(picker_confirm(true)),
            "next" | "tab" => Some(picker_command("picker.next")),
            "prev" => Some(picker_command("picker.prev")),
            "clear-line" => Some(picker_command("picker.clear_query")),
            "delete-word" => Some(picker_command("picker.delete_word")),
            _ => None,
        };
    }
    // Alt/Super-modified keys belong to the text input, not the picker.
    if modifiers.alt() || modifiers.logo() {
        return None;
    }
    match key {
        Key::Named(Named::Escape) => Some(picker_command("picker.cancel")),
        Key::Named(Named::Enter) => Some(picker_confirm(modifiers.shift() || modifiers.control())),
        Key::Named(Named::Tab) => {
            if modifiers.shift() {
                Some(picker_command("picker.prev"))
            } else {
                Some(picker_command("picker.next"))
            }
        }
        Key::Named(Named::ArrowUp) => Some(picker_command("picker.prev")),
        Key::Named(Named::ArrowDown) => Some(picker_command("picker.next")),
        Key::Named(Named::Space) if modifiers.control() => Some(picker_confirm(true)),
        Key::Character(s) if modifiers.control() => match s.to_ascii_lowercase().as_str() {
            "n" => Some(picker_command("picker.next")),
            "p" => Some(picker_command("picker.prev")),
            "u" => Some(picker_command("picker.clear_query")),
            "w" => Some(picker_command("picker.delete_word")),
            " " => Some(picker_confirm(true)),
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
    on_command: fn(CommandInvocation) -> M,
    on_backdrop_click: M,
    on_card_click: M,
    on_select_row: fn(usize) -> M,
    on_hover_row: fn(usize) -> M,
) -> Element<'a, M> {
    let palette = &theme.palette;
    let hairline = theme.hairline();
    let card_w = (window_width - 32.0).clamp(0.0, max_card_width.max(320.0));
    let font = theme.font();
    let bold_font = theme.bold_font();
    let row_h = theme.picker_row_height();

    let background = to_iced_color(palette.base01);
    let active_background = to_iced_color(palette.base02);
    let border_color = to_iced_color(palette.border_strong);
    let divider_color = to_iced_color(palette.base03);
    let prompt_color = to_iced_color(palette.base06);
    let prefix_color = to_iced_color(palette.base0d);
    let label_color = to_iced_color(palette.base05);
    let match_color = to_iced_color(palette.base0d);
    let marginalia_color = to_iced_color(palette.base0f);
    let meta_color = to_iced_color(palette.base04);

    let candidate_count_label = if let Some(note) = &picker.header_note {
        format!("{note} · {}", picker.candidates.len())
    } else {
        format!("{}", picker.candidates.len())
    };
    let header_row = row![
        text(picker.source.title())
            .font(bold_font)
            .size(theme.sizes.picker_marginalia)
            .color(meta_color)
            .wrapping(text::Wrapping::None),
        space::horizontal().width(Length::Fill),
        container(
            text(candidate_count_label)
                .font(font)
                .size(theme.sizes.picker_marginalia)
                .color(marginalia_color)
                .wrapping(text::Wrapping::None)
        )
        .align_x(Horizontal::Right),
    ]
    .padding([SPACING_SM, SPACING_MD])
    .align_y(Vertical::Center);

    let input = text_input(picker.source.query_placeholder(), &picker.query)
        .id(picker_input_id(picker.query_generation))
        .on_input(on_query)
        .font(font)
        .size(theme.sizes.picker_prompt)
        .padding([SPACING_XS, SPACING_XS])
        .width(Length::Fill)
        .style(move |_, _| text_input::Style {
            background: Background::Color(background),
            border: sharp_border(background, 0.0),
            // Transparent: the wrapper overlay renders the engine
            // query (see InterceptedInput::draw_overlay).
            placeholder: iced::Color::TRANSPARENT,
            value: iced::Color::TRANSPARENT,
            selection: active_background,
        });

    let intercepted = InterceptedInput {
        inner: input._boxed(),
        ime_preedit,
        on_command,
        picker_bindings,
        query: picker.query.clone(),
        generation: picker.query_generation,
        placeholder: picker.source.query_placeholder().to_owned(),
        font,
        text_size: theme.sizes.picker_prompt,
        char_advance: theme.char_advance(theme.sizes.picker_prompt),
        text_color: prompt_color,
        placeholder_color: marginalia_color,
        cursor_color: prompt_color,
    };
    // Type-swap on programmatic query changes (generation parity):
    // iced matches tree nodes by type, so alternating plain/container
    // wrappers recreates the TextInput state and forces the layout
    // value-sync that external query sets otherwise never trigger.
    let intercepted_input: Element<'a, M> = if picker.query_generation.is_multiple_of(2) {
        intercepted._boxed()
    } else {
        container(intercepted)
            .width(Length::Fill)
            .style(|_| container::Style::default())
            ._boxed()
    };

    let prompt_row = row![
        text(picker.source.prompt_prefix())
            .font(bold_font)
            .size(theme.sizes.picker_prompt)
            .color(prefix_color),
        intercepted_input,
    ]
    .spacing(SPACING_XS)
    .padding([SPACING_XS, SPACING_MD])
    .align_y(Vertical::Center);

    let prompt_divider = super::hairline_h(divider_color, hairline);

    let (start_idx, visible) = picker.visible_slice();
    let mut list_column = column![].width(Length::Fill);

    if visible.is_empty() {
        list_column = list_column.push(
            container(
                text(picker.source.empty_text(!picker.query.is_empty()))
                    .font(font)
                    .size(theme.sizes.picker_label)
                    .color(marginalia_color)
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Fill)
            .height(Length::Fixed(row_h))
            .padding([0.0, SPACING_MD])
            .align_y(Vertical::Center)
            ._boxed(),
        );
    } else {
        let marginalia_advance = theme.char_advance(theme.sizes.picker_marginalia);
        let label_advance = theme.char_advance(theme.sizes.picker_label);
        let row_inner_w = (card_w - SPACING_MD * 2.0).max(80.0);

        // Compute uniform right-aligned marginalia width if numeric page labels exist so column numbers align cleanly.
        let max_marginalia_px = visible
            .iter()
            .map(|c| c.marginalia.chars().count() as f32 * marginalia_advance + 8.0)
            .fold(0.0f32, f32::max)
            .min(row_inner_w * 0.40);

        for (rel_idx, candidate) in visible.iter().enumerate() {
            let abs_idx = start_idx + rel_idx;
            let is_selected = abs_idx == picker.selected;
            let row_background = if is_selected {
                active_background
            } else {
                background
            };
            let marginalia_width = if candidate.marginalia.is_empty() {
                0.0
            } else {
                max_marginalia_px.max(48.0).min(row_inner_w * 0.40)
            };
            let gap = if marginalia_width > 0.0 { 10.0 } else { 0.0 };
            let primary_avail_px = (row_inner_w - marginalia_width - gap).max(40.0);
            let max_primary_chars = (primary_avail_px / label_advance).floor().max(6.0) as usize;

            let primary_el = render_highlighted_label(
                theme,
                candidate,
                max_primary_chars,
                label_color,
                match_color,
            );
            let primary_box = container(primary_el)
                .width(Length::Fill)
                .clip(true)
                .align_y(Vertical::Center);

            let mut row_items = row![primary_box._boxed()].align_y(Vertical::Center);

            if !candidate.marginalia.is_empty() {
                let m_color = if is_selected {
                    meta_color
                } else {
                    marginalia_color
                };
                let max_marginalia_chars = ((marginalia_width - 4.0).max(20.0) / marginalia_advance)
                    .floor()
                    .max(4.0) as usize;
                // Head-truncate (keep the start, ellipsis at the end): showing
                // only the tail made long descriptions unreadable ("…n in
                // Library grid or list", or a single trailing char).
                let m_text = super::truncate_ellipsis(&candidate.marginalia, max_marginalia_chars);
                row_items = row_items.push(space::horizontal().width(Length::Fixed(gap))._boxed());
                row_items = row_items.push(
                    container(
                        text(m_text)
                            .font(font)
                            .size(theme.sizes.picker_marginalia)
                            .color(m_color)
                            .wrapping(text::Wrapping::None),
                    )
                    .width(Length::Fixed(marginalia_width))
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
                .style(move |_| solid_fill(row_background));

            list_column = list_column.push(
                mouse_area(row_container)
                    .on_enter(on_hover_row(abs_idx))
                    .on_press(on_select_row(abs_idx))
                    ._boxed(),
            );
        }
    }

    let card_body =
        column![header_row, prompt_row, prompt_divider, list_column].width(Length::Fixed(card_w));

    let card = mouse_area(
        container(card_body)
            .width(Length::Fixed(card_w))
            .style(move |_| sharp_card_style(background, border_color, hairline)),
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
    candidate: &PickerCandidate,
    max_chars: usize,
    base_color: iced::Color,
    hit_color: iced::Color,
) -> Element<'a, M> {
    let font = theme.font();
    let bold_font = theme.bold_font();
    let font_size = theme.sizes.picker_label;

    if candidate.match_indices.is_empty() {
        let s = super::truncate_ellipsis(&candidate.primary, max_chars);
        return text(s)
            .font(font)
            .size(font_size)
            .color(base_color)
            .wrapping(text::Wrapping::None)
            ._boxed();
    }

    let truncated = super::truncate_ellipsis(&candidate.primary, max_chars);
    let max_hit_idx = if truncated.len() == candidate.primary.len() {
        usize::MAX
    } else {
        max_chars.saturating_sub(1)
    };

    let mut spans: Vec<iced::advanced::text::Span<'_, ()>> = Vec::new();
    let mut current_text = String::new();
    let mut cur_hit = false;
    let mut m_pos = 0usize;
    let matches = &candidate.match_indices;

    for (idx, ch) in truncated.chars().enumerate() {
        while m_pos < matches.len() && (matches[m_pos] as usize) < idx {
            m_pos += 1;
        }
        let is_hit = idx < max_hit_idx && m_pos < matches.len() && (matches[m_pos] as usize) == idx;
        if idx > 0 && is_hit != cur_hit && !current_text.is_empty() {
            let color = if cur_hit { hit_color } else { base_color };
            let f = if cur_hit { bold_font } else { font };
            spans.push(span(std::mem::take(&mut current_text)).color(color).font(f));
        }
        cur_hit = is_hit;
        current_text.push(ch);
    }
    if !current_text.is_empty() {
        let color = if cur_hit { hit_color } else { base_color };
        let f = if cur_hit { bold_font } else { font };
        spans.push(span(current_text).color(color).font(f));
    }

    rich_text(spans)
        .size(font_size)
        .wrapping(text::Wrapping::None)
        ._boxed()
}
