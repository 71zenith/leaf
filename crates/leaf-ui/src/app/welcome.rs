use std::time::{SystemTime, UNIX_EPOCH};

use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{column, container, mouse_area, row, text};
use iced::{Background, Element, Length};

use leaf_core::config::RgbColor;
use leaf_core::pane::PaneId;

use crate::theme::{UiTheme, to_iced};
use crate::viewport::ViewportInteraction;

use super::{LeafApp, Message};

pub(super) fn resolve_username() -> String {
    for var in ["USER", "LOGNAME", "USERNAME"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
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

impl LeafApp {
    pub(super) fn compute_home_username_color(
        p: &leaf_core::config::ThemePalette,
        slot: usize,
    ) -> RgbColor {
        let raw = [
            p.base08, p.base09, p.base0a, p.base0b, p.base0c, p.base0d, p.base0e,
        ];
        let mut unique: Vec<RgbColor> = Vec::with_capacity(raw.len());
        for c in raw {
            if !unique.iter().any(|u| {
                (u.r - c.r).abs() < 0.005 && (u.g - c.g).abs() < 0.005 && (u.b - c.b).abs() < 0.005
            }) {
                unique.push(c);
            }
        }
        let chromatic: Vec<RgbColor> = unique
            .iter()
            .copied()
            .filter(|c| (c.r - c.g).abs() > 0.01 || (c.g - c.b).abs() > 0.01)
            .collect();
        let pool = if chromatic.is_empty() {
            &unique
        } else {
            &chromatic
        };
        pool[slot % pool.len()]
    }

    pub(super) fn view_home_screen<'a>(
        &self,
        ui: &UiTheme,
        pane_id: PaneId,
    ) -> Element<'a, Message> {
        let p = &ui.palette;
        let font = ui.font();
        let font_bold = ui.font_bold();
        let bg = to_iced(p.base00);
        let fg = to_iced(p.base05);
        let muted = to_iced(p.base04);
        let key_col = to_iced(p.base0d);
        let rule_col = to_iced(p.base03);
        let user_col = to_iced(self.home_user_color_cached);

        let greeting_sz = (ui.sizes.picker_prompt * 1.55).round();
        let hint_sz = ui.sizes.statusline;

        // Config-driven greeting: [welcome] message/show_username.
        let welcome_cfg = &self.engine.config().raw.welcome;
        let mut greeting = row![].align_y(Vertical::Center);
        if !welcome_cfg.message.trim().is_empty() {
            greeting = greeting.push(
                text(format!("{}, ", welcome_cfg.message.trim()))
                    .font(font)
                    .size(greeting_sz)
                    .color(fg)
                    .wrapping(text::Wrapping::None),
            );
        }
        if welcome_cfg.show_username {
            greeting = greeting.push(
                text(self.username.clone())
                    .font(font_bold)
                    .size(greeting_sz)
                    .color(user_col)
                    .wrapping(text::Wrapping::None),
            );
        }
        if welcome_cfg.message.trim().is_empty() && !welcome_cfg.show_username {
            greeting = greeting.push(
                text("welcome")
                    .font(font)
                    .size(greeting_sz)
                    .color(fg)
                    .wrapping(text::Wrapping::None),
            );
        }

        let rule_w = (greeting_sz * 10.5).round().max(220.0);
        let rule = container(crate::widgets::hairline_h(rule_col, ui.hairline()))
            .width(Length::Fixed(rule_w));

        let hint_row = |key: &str, desc: &str| -> Element<'a, Message> {
            row![
                container(
                    text(key.to_owned())
                        .font(font_bold)
                        .size(hint_sz)
                        .color(key_col)
                        .wrapping(text::Wrapping::None)
                )
                .width(Length::Fixed((ui.char_advance(hint_sz) * 9.0).ceil())),
                text(desc.to_owned())
                    .font(font)
                    .size(hint_sz)
                    .color(muted)
                    .wrapping(text::Wrapping::None),
            ]
            .spacing(8.0)
            .align_y(Vertical::Center)
            ._boxed()
        };

        // Shortcut rows come from the effective welcome keymap: each
        // configured token resolves to its binding label, unbound
        // tokens (removed in user config) are skipped.
        let mut hints_col = column![].spacing(6.0);
        for token in &welcome_cfg.shortcuts {
            if let Some(label) = self.engine.welcome_shortcut_label(token) {
                hints_col = hints_col.push(hint_row(token, &label));
            }
        }
        let hints = hints_col;

        let body = column![greeting, rule, hints]
            .spacing(14.0)
            .align_x(Horizontal::Center);

        let box_el = container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .style(move |_| container::Style {
                background: Some(Background::Color(bg)),
                ..Default::default()
            });

        mouse_area(box_el)
            .on_press(Message::Viewport(ViewportInteraction::FocusPane(pane_id)))
            ._boxed()
    }
}
