use iced::advanced::Shell;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::Renderer as _;
use iced::advanced::text::Renderer as _;
use iced::advanced::widget::{self, Tree, Widget};
use iced::alignment::{Horizontal, Vertical};
use iced::keyboard::{self, Key, key::Named};
use iced::mouse;
use iced::widget::{column, container, mouse_area, rich_text, row, span, text, text_input};
use iced::{Background, Element, Event, Length, Rectangle, Size};

use std::collections::BTreeMap;

use leaf_core::command::CommandInvocation;
use leaf_core::config::BindingValue;
use leaf_core::picker::{PickerCandidate, PickerEdit, PickerState};

use super::{h_fill, h_gap, label, sharp_card_style, solid_fill, v_fill, v_gap};
use crate::theme::{SPACING_MD, SPACING_SM, SPACING_XS, UiTheme, sharp_border, to_iced_color};

/// Stable TextInput id used only as the focus/IME shell; `PickerState` owns the query and cursor.
pub const PICKER_INPUT_ID: &str = "leaf-picker-input";

struct InterceptedInput<'a, M> {
    inner: Element<'a, M>,
    ime_preedit: bool,
    on_command: fn(CommandInvocation) -> M,
    on_edit: fn(PickerEdit, Option<u32>) -> M,
    picker_bindings: &'a BTreeMap<String, BindingValue>,
    query: String,
    cursor: usize,
    masks_query: bool,
    placeholder: String,
    font: iced::Font,
    text_size: f32,
    char_advance: f32,
    text_color: iced::Color,
    placeholder_color: iced::Color,
    cursor_color: iced::Color,
    cursor_text_color: iced::Color,
}

impl<'a, M> widget::Meta for InterceptedInput<'a, M> {}

#[derive(Default)]
struct InterceptedState {
    preedit: String,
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
            // Held Enter/Esc must not re-commit a freshly opened picker (or unwind two tiers)
            // on autorepeat; navigation repeats and typing still flow through.
            if *repeat && matches!(command.name.as_str(), "picker.confirm" | "picker.cancel") {
                shell.capture_event();
                return;
            }
            shell.publish((self.on_command)(command));
            shell.capture_event();
            return;
        }
        if let Some((edit, repeat_code)) = self.intercept_edit(event, layout, cursor, tree) {
            shell.publish((self.on_edit)(edit, repeat_code));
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

impl<'a, M> InterceptedInput<'a, M> {
    fn intercept_edit(
        &self,
        event: &Event,
        layout: Layout,
        cursor: mouse::Cursor,
        tree: &mut Tree,
    ) -> Option<(PickerEdit, Option<u32>)> {
        let state = tree.state.downcast_mut::<InterceptedState>();
        let query_chars = self.query.chars().count();
        match event {
            Event::Keyboard(keyboard::Event::KeyPressed {
                modified_key: Key::Character(text),
                modifiers,
                ..
            }) if !self.ime_preedit
                && modifiers.control()
                && !modifiers.alt()
                && !modifiers.logo() =>
            {
                match text.as_str() {
                    "a" | "A" => Some((PickerEdit::Home, None)),
                    "e" | "E" => Some((PickerEdit::End, None)),
                    _ => None,
                }
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                modified_key: Key::Character(text),
                modifiers,
                physical_key,
                repeat,
                ..
            }) if !self.ime_preedit
                && !modifiers.control()
                && !modifiers.alt()
                && !modifiers.logo() =>
            {
                let repeat_code = (*repeat)
                    .then(|| crate::input::physical_key_to_code(physical_key))
                    .flatten();
                Some((PickerEdit::Insert(text.to_string()), repeat_code))
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                modified_key: Key::Named(named),
                modifiers,
                physical_key,
                repeat,
                ..
            }) if !self.ime_preedit
                && !modifiers.control()
                && !modifiers.alt()
                && !modifiers.logo() =>
            {
                let repeat_code = (*repeat)
                    .then(|| crate::input::physical_key_to_code(physical_key))
                    .flatten();
                match named {
                    Named::Space => Some((PickerEdit::Insert(" ".to_owned()), repeat_code)),
                    Named::Backspace => Some((PickerEdit::Backspace, None)),
                    Named::Delete => Some((PickerEdit::Delete, None)),
                    Named::ArrowLeft => Some((PickerEdit::MoveLeft, None)),
                    Named::ArrowRight => Some((PickerEdit::MoveRight, None)),
                    Named::Home => Some((PickerEdit::Home, None)),
                    Named::End => Some((PickerEdit::End, None)),
                    _ => None,
                }
            }
            Event::InputMethod(iced::advanced::input_method::Event::Commit(text)) => {
                state.preedit.clear();
                Some((PickerEdit::Insert(text.clone()), None))
            }
            Event::InputMethod(iced::advanced::input_method::Event::Preedit(text, _)) => {
                state.preedit.clone_from(text);
                None
            }
            Event::InputMethod(iced::advanced::input_method::Event::Closed) => {
                state.preedit.clear();
                None
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                if cursor.is_over(layout.bounds()) =>
            {
                let col = if let Some(point) = cursor.position() {
                    let bounds = layout.bounds();
                    let avail_w = (bounds.width - SPACING_XS * 2.0 - 2.0).max(1.0);
                    let adv = self.char_advance.max(1.0);
                    let cell_w = |ch: char| -> f32 {
                        if self.masks_query {
                            adv
                        } else if is_wide_picker_char(ch) {
                            adv * 2.0
                        } else {
                            adv
                        }
                    };
                    let cur_px: f32 = self
                        .query
                        .chars()
                        .take(self.cursor.min(query_chars))
                        .map(cell_w)
                        .sum();
                    let scroll_x = (cur_px - avail_w).max(0.0);
                    let rel = (point.x - (bounds.x + SPACING_XS) + scroll_x).max(0.0);
                    let mut x = 0.0f32;
                    let mut hit = query_chars;
                    for (idx, ch) in self.query.chars().enumerate() {
                        let w = cell_w(ch);
                        if rel < x + w * 0.5 {
                            hit = idx;
                            break;
                        }
                        x += w;
                    }
                    hit
                } else {
                    query_chars
                };
                Some((PickerEdit::SetCursor(col), None))
            }
            _ => None,
        }
    }

    fn draw_overlay(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        layout: Layout,
        viewport: &Rectangle,
    ) {
        use iced::advanced::text::Paragraph as _;
        type Para = <iced::Renderer as iced::advanced::text::Renderer>::Paragraph;

        let bounds = layout.bounds();
        let state = tree.state.downcast_ref::<InterceptedState>();
        let text_x = bounds.x + SPACING_XS;
        let text_y = bounds.y + SPACING_XS;
        let clip = bounds.intersection(viewport).unwrap_or(bounds);
        let mk_spec = |content: String, width: f32| iced::advanced::text::Text {
            content,
            bounds: Size {
                width,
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
        let mk_para = |content: &str| {
            Para::with_text(iced::advanced::text::Text {
                content,
                bounds: Size {
                    width: f32::INFINITY,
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
            })
        };
        let measure_width = |s: &str| -> f32 {
            if s.is_empty() {
                return 0.0;
            }
            // Append a sentinel glyph so the shaper never trims trailing spaces when measuring.
            let sentinel = mk_para("M");
            let joined = format!("{s}M");
            let combined = mk_para(&joined);
            (combined.min_bounds().width - sentinel.min_bounds().width).max(0.0)
        };
        let measure_cell = |ch: Option<char>| -> f32 {
            match ch {
                Some(c) => {
                    let s = c.to_string();
                    let w = measure_width(&s);
                    if w > 1.0 {
                        w
                    } else {
                        self.char_advance.max(6.0)
                    }
                }
                None => self.char_advance.max(6.0),
            }
        };
        let line_h = mk_para("Mg").min_bounds().height.max(self.text_size);
        let cursor_h = line_h.min((bounds.height - SPACING_XS * 2.0).max(1.0));
        let draw_block_cursor = |renderer: &mut iced::Renderer, x: f32, w: f32| {
            renderer.fill_quad(
                iced::advanced::renderer::Quad {
                    bounds: Rectangle {
                        x,
                        y: text_y,
                        width: w,
                        height: cursor_h,
                    },
                    border: iced::Border::default(),
                    shadow: iced::Shadow::default(),
                    snap: true,
                },
                self.cursor_color,
            );
        };
        if self.query.is_empty() && state.preedit.is_empty() {
            draw_block_cursor(renderer, text_x, measure_cell(None));
            renderer.fill_text(
                mk_spec(self.placeholder.clone(), f32::INFINITY),
                iced::Point::new(text_x, text_y),
                self.placeholder_color,
                clip,
            );
            return;
        }
        let mask = |s: &str| {
            if self.masks_query {
                "•".repeat(s.chars().count())
            } else {
                s.to_owned()
            }
        };
        let display_query = mask(&self.query);
        let display_preedit = mask(&state.preedit);
        let query_chars = display_query.chars().count();
        let cursor = self.cursor.min(query_chars);
        let before: String = display_query.chars().take(cursor).collect();
        let current_ch = display_query.chars().nth(cursor);
        let cell_w = measure_cell(current_ch);
        let cursor_offset_px = measure_width(&before);
        let avail_w = (bounds.width - SPACING_XS * 2.0 - cell_w).max(1.0);
        let scroll_x = (cursor_offset_px - avail_w).max(0.0);
        let origin_x = text_x - scroll_x;
        let cursor_x = (origin_x + cursor_offset_px).clamp(text_x, text_x + avail_w);

        // Draw the cursor first, then all text in one pass so moving it never re-spaces glyphs.
        draw_block_cursor(renderer, cursor_x, cell_w);

        let full_text = if display_preedit.is_empty() {
            display_query
        } else {
            let after: String = display_query.chars().skip(cursor).collect();
            format!("{before}{display_preedit}{after}")
        };
        renderer.fill_text(
            mk_spec(full_text, f32::INFINITY),
            iced::Point::new(origin_x, text_y),
            self.text_color,
            clip,
        );

        // Invert the single character under the block cursor for crisp readability.
        if display_preedit.is_empty()
            && let Some(ch) = current_ch
        {
            renderer.fill_text(
                mk_spec(ch.to_string(), f32::INFINITY),
                iced::Point::new(cursor_x, text_y),
                self.cursor_text_color,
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

fn picker_confirm(secondary: bool) -> CommandInvocation {
    if secondary {
        CommandInvocation::new("picker.confirm").with_args(vec!["secondary".to_owned()])
    } else {
        CommandInvocation::new("picker.confirm")
    }
}

/// Canonical picker token for a key event, built through the shared raw-key conversion
/// so picker and keymap tokens cannot drift apart.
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

/// The picker action a key press maps to, as a registered command. Configured
/// [keymap.picker] bindings win; unmapped tokens fall back to the built-ins below.
pub fn match_picker_command(
    key: &Key,
    modifiers: keyboard::Modifiers,
    bindings: &BTreeMap<String, BindingValue>,
) -> Option<CommandInvocation> {
    if let Some(token) = picker_key_token(key, modifiers) {
        if matches!(
            bindings.get(&token),
            Some(BindingValue::Detailed { unbind: true, .. })
        ) {
            return None;
        }
        if let Some(action) = picker_action_name(bindings, &token) {
            return match action.as_str() {
                "cancel" => Some(CommandInvocation::new("picker.cancel")),
                "confirm" => Some(picker_confirm(false)),
                "confirm-split" => Some(picker_confirm(true)),
                "next" | "tab" => Some(CommandInvocation::new("picker.next")),
                "prev" => Some(CommandInvocation::new("picker.prev")),
                "clear-line" => Some(CommandInvocation::new("picker.clear_query")),
                "delete-word" => Some(CommandInvocation::new("picker.delete_word")),
                other => {
                    tracing::warn!(token = %token, action = %other, "unknown picker binding action");
                    None
                }
            };
        }
    }
    // Alt/Super-modified keys belong to the text input, not the picker.
    if modifiers.alt() || modifiers.logo() {
        return None;
    }
    match key {
        Key::Named(Named::Escape) => Some(CommandInvocation::new("picker.cancel")),
        Key::Named(Named::Enter) => Some(picker_confirm(modifiers.shift() || modifiers.control())),
        Key::Named(Named::Tab) => Some(CommandInvocation::new(if modifiers.shift() {
            "picker.prev"
        } else {
            "picker.next"
        })),
        Key::Named(Named::ArrowUp) => Some(CommandInvocation::new("picker.prev")),
        Key::Named(Named::ArrowDown) => Some(CommandInvocation::new("picker.next")),
        Key::Named(Named::Space) if modifiers.control() => Some(picker_confirm(true)),
        Key::Character(s) if modifiers.control() => match s.to_ascii_lowercase().as_str() {
            "n" | "j" => Some(CommandInvocation::new("picker.next")),
            "p" | "k" => Some(CommandInvocation::new("picker.prev")),
            "u" => Some(CommandInvocation::new("picker.clear_query")),
            "w" => Some(CommandInvocation::new("picker.delete_word")),
            " " => Some(picker_confirm(true)),
            _ => None,
        },
        _ => None,
    }
}

pub struct PickerFrame {
    pub max_card_width: f32,
    pub window_width: f32,
    pub ime_preedit: bool,
    pub search_badge: Option<String>,
}

pub struct PickerMessages<M> {
    pub on_edit: fn(PickerEdit, Option<u32>) -> M,
    pub on_noop: fn(String) -> M,
    pub on_command: fn(CommandInvocation) -> M,
    pub on_backdrop_click: M,
    pub on_card_click: M,
    pub on_select_row: fn(usize) -> M,
    pub on_hover_row: fn(usize) -> M,
}

pub fn picker_modal<'a, M: Clone + 'a>(
    theme: &UiTheme,
    picker: &'a PickerState,
    picker_bindings: &'a BTreeMap<String, BindingValue>,
    frame: PickerFrame,
    messages: PickerMessages<M>,
) -> Element<'a, M> {
    let PickerFrame {
        max_card_width,
        window_width,
        ime_preedit,
        search_badge,
    } = frame;
    let PickerMessages {
        on_edit,
        on_noop,
        on_command,
        on_backdrop_click,
        on_card_click,
        on_select_row,
        on_hover_row,
    } = messages;
    let palette = &theme.palette;
    let hairline = theme.hairline();
    let card_w = (window_width - 32.0).clamp(0.0, max_card_width.max(320.0));
    let font = theme.font();
    let bold_font = theme.bold_font();
    let row_h = theme.picker_row_height();

    let background = to_iced_color(palette.base01);
    let active_background = theme.selection_bg();
    let border_color = to_iced_color(palette.border_strong);
    let divider_color = to_iced_color(palette.base03);
    let prompt_color = to_iced_color(palette.base06);
    let prefix_color = to_iced_color(palette.base0d);
    let label_color = to_iced_color(palette.base05);
    let match_color = to_iced_color(palette.base0d);
    let marginalia_color = to_iced_color(palette.base04);

    let count_str = if !picker.query.trim().is_empty() && !picker.raw_items.is_empty() {
        format!("{} / {}", picker.candidates.len(), picker.raw_items.len())
    } else {
        format!("{}", picker.candidates.len())
    };
    let is_password = picker.source.masks_query();
    let candidate_count_label = if is_password {
        picker.header_note.clone().unwrap_or_default()
    } else if let Some(note) = &picker.header_note {
        format!("{note} · {count_str}")
    } else {
        count_str
    };
    let mut header_row = row![
        label(
            picker.source.title(),
            bold_font,
            theme.sizes.picker_marginalia(),
            marginalia_color,
        ),
        h_fill(),
    ]
    .padding([SPACING_SM, SPACING_MD])
    .align_y(Vertical::Center);
    if !candidate_count_label.is_empty() {
        header_row = header_row.push(
            container(label(
                candidate_count_label,
                font,
                theme.sizes.picker_marginalia(),
                marginalia_color,
            ))
            .align_x(Horizontal::Right)
            ._boxed(),
        );
    }

    let input = text_input(picker.source.query_placeholder(), "")
        .id(PICKER_INPUT_ID)
        .on_input(on_noop)
        .font(font)
        .size(theme.sizes.picker)
        .padding([SPACING_XS, SPACING_XS])
        .width(Length::Fill)
        .style(move |_, _| text_input::Style {
            background: Background::Color(background),
            border: sharp_border(background, 0.0),
            // Transparent: the wrapper overlay draws the query (InterceptedInput::draw_overlay).
            placeholder: iced::Color::TRANSPARENT,
            value: iced::Color::TRANSPARENT,
            selection: active_background,
        });

    let intercepted_input: Element<'a, M> = InterceptedInput {
        inner: input._boxed(),
        ime_preedit,
        on_command,
        on_edit,
        picker_bindings,
        query: picker.query.clone(),
        cursor: picker.query_cursor,
        masks_query: is_password,
        placeholder: picker.source.query_placeholder().to_owned(),
        font,
        text_size: theme.sizes.picker,
        char_advance: theme.char_advance(theme.sizes.picker),
        text_color: prompt_color,
        placeholder_color: marginalia_color,
        cursor_color: prompt_color,
        cursor_text_color: background,
    }
    ._boxed();

    let mut prompt_row = row![
        text(picker.source.prompt_prefix())
            .font(bold_font)
            .size(theme.sizes.picker)
            .color(prefix_color),
        intercepted_input,
    ]
    .spacing(SPACING_XS)
    .padding([SPACING_XS, SPACING_MD])
    .align_y(Vertical::Center);
    if let Some(badge) = search_badge {
        prompt_row = prompt_row.push(label(badge, font, theme.sizes.caption, marginalia_color));
    }

    let prompt_divider = super::hairline_h(divider_color, hairline);

    let (start_idx, visible) = picker.visible_slice();
    let mut list_column = column![].width(Length::Fill);

    if visible.is_empty() && !is_password {
        list_column = list_column.push(
            container(label(
                picker.source.empty_text(!picker.query.is_empty()),
                font,
                theme.sizes.picker,
                marginalia_color,
            ))
            .width(Length::Fill)
            .height(Length::Fixed(row_h))
            .padding([0.0, SPACING_MD])
            .align_y(Vertical::Center)
            ._boxed(),
        );
    } else {
        let marginalia_advance = theme.char_advance(theme.sizes.picker_marginalia());
        let label_advance = theme.char_advance(theme.sizes.picker);
        let row_inner_w = (card_w - SPACING_MD * 2.0).max(80.0);

        // Uniform right-aligned marginalia width so numeric page labels align in a column.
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
            let gap = if marginalia_width > 0.0 {
                SPACING_MD
            } else {
                0.0
            };
            let show_frec_dot = picker.query.trim().is_empty()
                && matches!(
                    picker.source,
                    leaf_core::picker::PickerSource::Commands { .. }
                )
                && candidate.is_frequent;
            let dot_reserve = if show_frec_dot {
                label_advance * 2.0
            } else {
                0.0
            };
            let primary_avail_px = (row_inner_w - marginalia_width - gap - dot_reserve).max(40.0);
            let max_primary_chars = (primary_avail_px / label_advance).floor().max(6.0) as usize;

            let dim_ns = matches!(
                picker.source,
                leaf_core::picker::PickerSource::Commands { .. }
            );
            let primary_el = render_highlighted_label(
                theme,
                candidate,
                max_primary_chars,
                label_color,
                if dim_ns {
                    marginalia_color
                } else {
                    label_color
                },
                match_color,
            );
            let primary_box = container(primary_el)
                .width(Length::Fill)
                .clip(true)
                .align_y(Vertical::Center);

            let mut row_items = row![].align_y(Vertical::Center);
            if show_frec_dot {
                row_items = row_items.push(label("• ", bold_font, theme.sizes.picker, match_color));
            }
            row_items = row_items.push(primary_box._boxed());

            if !candidate.marginalia.is_empty() {
                let max_marginalia_chars = ((marginalia_width - 4.0).max(20.0) / marginalia_advance)
                    .floor()
                    .max(4.0) as usize;
                // Keep path filenames visible in Buffers by left-truncating the path
                // after its format/page prefix; head-truncate normal descriptions.
                let m_text = if picker.source == leaf_core::picker::PickerSource::Buffers
                    && let Some((prefix, path)) = candidate.marginalia.split_once("  ")
                {
                    let prefix_chars = prefix.chars().count();
                    let sep_chars = 2usize;
                    if max_marginalia_chars > prefix_chars + sep_chars + 4 {
                        let path_budget = max_marginalia_chars - prefix_chars - sep_chars;
                        format!(
                            "{prefix}  {}",
                            super::truncate_left_ellipsis(path, path_budget)
                        )
                    } else {
                        super::truncate_left_ellipsis(path, max_marginalia_chars)
                    }
                } else {
                    super::truncate_ellipsis(&candidate.marginalia, max_marginalia_chars)
                };
                row_items = row_items.push(h_gap(gap)).push(
                    container(label(
                        m_text,
                        font,
                        theme.sizes.picker_marginalia(),
                        marginalia_color,
                    ))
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

    let list_section: Element<'a, M> = super::with_scroll_hairline(
        list_column._boxed(),
        start_idx,
        picker.visible_rows,
        picker.candidates.len(),
        Length::Fixed(visible.len() as f32 * row_h),
        active_background,
        marginalia_color,
    );

    let selected_detail = picker
        .selected_candidate()
        .and_then(|c| c.detail.as_deref())
        .filter(|d| !d.is_empty());
    let mut card_items =
        column![header_row._boxed(), prompt_row._boxed()].width(Length::Fixed(card_w));
    if let Some(detail) = selected_detail {
        card_items = card_items.push(
            container(label(detail, font, theme.sizes.caption, marginalia_color))
                .width(Length::Fill)
                .padding([0.0, SPACING_MD])
                .clip(true)
                ._boxed(),
        );
    }
    let card_body = card_items.push(prompt_divider._boxed()).push(list_section);

    let card = mouse_area(
        container(card_body)
            .width(Length::Fixed(card_w))
            .padding(hairline)
            .style(move |_| sharp_card_style(background, border_color, hairline)),
    )
    .on_press(on_card_click);

    let modal_shell = container(
        column![v_gap(theme.header_height() + 30.0), card, v_fill()]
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
    ns_color: iced::Color,
    hit_color: iced::Color,
) -> Element<'a, M> {
    let font = theme.font();
    let bold_font = theme.bold_font();
    let font_size = theme.sizes.picker;
    let ns_end = if ns_color != base_color {
        candidate
            .primary
            .find('.')
            .map(|b| candidate.primary[..=b].chars().count())
            .unwrap_or(0)
    } else {
        0
    };

    if candidate.match_indices.is_empty() && ns_end == 0 {
        let s = super::truncate_ellipsis(&candidate.primary, max_chars);
        return label(s, font, font_size, base_color);
    }

    let truncated = super::truncate_ellipsis(&candidate.primary, max_chars);
    let max_hit_idx = if truncated == candidate.primary {
        usize::MAX
    } else {
        max_chars.saturating_sub(1)
    };

    let mut spans: Vec<iced::advanced::text::Span<'_, ()>> = Vec::new();
    let mut current_text = String::new();
    let mut cur_kind = 0u8; // 0 = base, 1 = hit, 2 = ns
    let mut m_pos = 0usize;
    let matches = &candidate.match_indices;

    let span_style = |kind: u8| match kind {
        1 => (hit_color, bold_font),
        2 => (ns_color, font),
        _ => (base_color, font),
    };
    for (idx, ch) in truncated.chars().enumerate() {
        while m_pos < matches.len() && (matches[m_pos] as usize) < idx {
            m_pos += 1;
        }
        let is_hit = idx < max_hit_idx && m_pos < matches.len() && (matches[m_pos] as usize) == idx;
        let kind = if is_hit {
            1
        } else if idx < ns_end && idx < max_hit_idx {
            2
        } else {
            0
        };
        if idx > 0 && kind != cur_kind && !current_text.is_empty() {
            let (color, f) = span_style(cur_kind);
            spans.push(span(std::mem::take(&mut current_text)).color(color).font(f));
        }
        cur_kind = kind;
        current_text.push(ch);
    }
    if !current_text.is_empty() {
        let (color, f) = span_style(cur_kind);
        spans.push(span(current_text).color(color).font(f));
    }

    rich_text(spans)
        .size(font_size)
        .wrapping(text::Wrapping::None)
        ._boxed()
}

fn is_wide_picker_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    )
}
