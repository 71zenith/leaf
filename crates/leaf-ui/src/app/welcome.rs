use std::time::{SystemTime, UNIX_EPOCH};

use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, mouse_area, row, text};
use iced::{Element, Length};

use leaf_core::config::{RgbColor, ThemePalette};
use leaf_core::pane::PaneId;

use crate::theme::{SPACING_LG, SPACING_SM, UiTheme, to_iced_color};
use crate::viewport::ViewportInteraction;
use crate::widgets::solid_fill;

use super::{LeafApp, Message};

pub(super) fn resolve_username() -> String {
    for var in ["USER", "LOGNAME", "USERNAME"] {
        if let Ok(value) = std::env::var(var) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    "leaf".to_owned()
}

pub(super) fn random_accent_slot() -> usize {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    let mut x = nanos ^ ((std::process::id() as u64) << 17);
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    (x as usize) % 7
}

pub(super) fn home_username_color(palette: &ThemePalette, slot: usize) -> RgbColor {
    let raw = [
        palette.base08,
        palette.base09,
        palette.base0a,
        palette.base0b,
        palette.base0c,
        palette.base0d,
        palette.base0e,
    ];
    let mut unique: Vec<RgbColor> = Vec::with_capacity(raw.len());
    for color in raw {
        if !unique.iter().any(|existing| {
            (existing.r - color.r).abs() < 0.005
                && (existing.g - color.g).abs() < 0.005
                && (existing.b - color.b).abs() < 0.005
        }) {
            unique.push(color);
        }
    }
    let chromatic: Vec<RgbColor> = unique
        .iter()
        .copied()
        .filter(|color| (color.r - color.g).abs() > 0.01 || (color.g - color.b).abs() > 0.01)
        .collect();
    let pool = if chromatic.is_empty() {
        &unique
    } else {
        &chromatic
    };
    pool[slot % pool.len()]
}

impl LeafApp {
    pub(super) fn view_home_screen<'a>(
        &self,
        ui: &UiTheme,
        pane_id: PaneId,
    ) -> Element<'a, Message> {
        let palette = &ui.palette;
        let font = ui.font();
        let bold_font = ui.bold_font();
        let background = to_iced_color(palette.base00);
        let foreground = to_iced_color(palette.base05);
        let muted = to_iced_color(palette.base04);
        let key_color = to_iced_color(palette.base0d);
        let rule_color = to_iced_color(palette.base03);
        let username_color = to_iced_color(self.home_user_color);

        let greeting_size = (ui.sizes.picker * 1.55).round();
        let hint_size = ui.sizes.chrome;

        let welcome_config = &self.engine.config().raw.welcome;
        let mut greeting = row![].align_y(Vertical::Center);
        if !welcome_config.message.trim().is_empty() {
            greeting = greeting.push(
                text(format!("{}, ", welcome_config.message.trim()))
                    .font(font)
                    .size(greeting_size)
                    .color(foreground)
                    .wrapping(text::Wrapping::None),
            );
        }
        if welcome_config.show_username {
            greeting = greeting.push(
                text(self.username.clone())
                    .font(bold_font)
                    .size(greeting_size)
                    .color(username_color)
                    .wrapping(text::Wrapping::None),
            );
        }
        if welcome_config.message.trim().is_empty() && !welcome_config.show_username {
            greeting = greeting.push(
                text("welcome")
                    .font(font)
                    .size(greeting_size)
                    .color(foreground)
                    .wrapping(text::Wrapping::None),
            );
        }

        let rule_width = (greeting_size * 10.5).round().max(220.0);
        let rule = container(crate::widgets::hairline_h(rule_color, ui.hairline()))
            .width(Length::Fixed(rule_width));

        let hint_row = |key: &str,
                        description: &str,
                        action: Option<leaf_core::command::CommandInvocation>|
         -> Element<'a, Message> {
            let r = row![
                container(
                    text(key.to_owned())
                        .font(bold_font)
                        .size(hint_size)
                        .color(key_color)
                        .wrapping(text::Wrapping::None)
                )
                .width(Length::Fixed((ui.char_advance(hint_size) * 9.0).ceil())),
                text(description.to_owned())
                    .font(font)
                    .size(hint_size)
                    .color(muted)
                    .wrapping(text::Wrapping::None),
            ]
            .spacing(SPACING_SM)
            .align_y(Vertical::Center);
            if let Some(cmd) = action {
                mouse_area(container(r).padding([2.0, crate::theme::SPACING_XS]))
                    .interaction(iced::mouse::Interaction::Pointer)
                    .on_press(Message::PickerCommand(cmd))
                    ._boxed()
            } else {
                container(r)
                    .padding([2.0, crate::theme::SPACING_XS])
                    ._boxed()
            }
        };

        // Shortcut rows come from the effective welcome keymap: each
        // configured token resolves to its binding label, unbound
        // tokens (removed in user config) are skipped.
        let mut hints = column![].spacing(SPACING_SM);
        for token in &welcome_config.shortcuts {
            if let Some(label) = self.engine.welcome_shortcut_label(token) {
                let action = self.engine.welcome_shortcut_action(token);
                hints = hints.push(hint_row(token, &label, action));
            }
        }

        let mut body = column![greeting, rule, hints]
            .spacing(SPACING_LG)
            .align_x(Horizontal::Center);

        // Single-row "last read" resume link — tasteful, zero bloat.
        if let Some((path, title, pct)) = self.engine.last_read_book() {
            let resume_rule = container(crate::widgets::hairline_h(rule_color, ui.hairline()))
                .width(Length::Fixed(rule_width))
                ._boxed();
            let display_title = crate::widgets::truncate_ellipsis(&title, 34);
            let mut resume_row = row![
                text("LAST")
                    .font(bold_font)
                    .size(ui.sizes.caption)
                    .color(muted)
                    .wrapping(text::Wrapping::None)
                    ._boxed(),
                text(display_title)
                    .font(font)
                    .size(hint_size)
                    .color(foreground)
                    .wrapping(text::Wrapping::None)
                    ._boxed(),
            ]
            .spacing(SPACING_SM)
            .align_y(Vertical::Center);
            if let Some(p) = pct {
                resume_row = resume_row.push(
                    text(format!("{p}%"))
                        .font(bold_font)
                        .size(ui.sizes.caption)
                        .color(key_color)
                        .wrapping(text::Wrapping::None)
                        ._boxed(),
                );
            }
            let resume_btn = mouse_area(container(resume_row).padding([4.0, SPACING_SM]))
                .interaction(iced::mouse::Interaction::Pointer)
                .on_press(Message::OpenPath(path))
                ._boxed();
            body = body.push(resume_rule);
            body = body.push(resume_btn);
        }

        let box_el = container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .style(move |_| solid_fill(background));

        mouse_area(box_el)
            .on_press(Message::Viewport(ViewportInteraction::FocusPane(pane_id)))
            ._boxed()
    }
}
