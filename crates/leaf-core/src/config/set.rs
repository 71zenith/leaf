//! `:set <key> <value>` parsing, mutation, clamping, and key-list metadata.
//!
//! Owns the `:set` schema so `engine/commands_set.rs` only applies typed
//! side-effects and surfaces errors as toasts.

use super::{ConfigFile, WindowOverrides};
use crate::highlights::HighlightColor;
use crate::pane::{ReadingDirection, ScrollMode, ShaderMode, SpreadMode};

/// Usage summary shown when `:set` is invoked without `<key> <value>`.
pub const SET_KEYS_HELP: &str = "Keys: shader, preserve_images, highlight_color, spread, spread_offset, direction, scroll_mode, crop_margins, sync_scroll, zen, smooth_scroll, auto_hide_cursor, cursor_hide_delay_ms, show_header, show_statusline, show_progress_bar, font_family, scroll_step_px, auto_scroll_speed_px, auto_scroll_step_px, zoom_step, wheel_zoom_step, half_page_ratio, wheel_scroll_px, prefetch_pages, search.wrap, search.whole_word, dict.ocr_pipe, epub.enabled|font_family|font_size|page_width|page_height|margin";

/// Engine follow-up actions requested by a successful `:set` mutation.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SetOutcome {
    pub persist_pane: bool,
    pub reset_norm_x: bool,
    pub stop_smooth_scroll: bool,
    pub ensure_visible_images: bool,
    pub ensure_crop_text: bool,
    pub schedule_active: bool,
    pub schedule_all_and_stage: bool,
    pub sync_scroll_step: bool,
    pub sync_epub_font: bool,
    pub reflow_epubs: bool,
    pub set_zen: Option<bool>,
    pub set_sync_scroll: Option<bool>,
    pub set_whole_word: Option<bool>,
}

/// User-facing validation error from `:set`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetError {
    pub title: &'static str,
    pub message: String,
}

impl SetError {
    fn new(title: &'static str, message: impl Into<String>) -> Self {
        Self {
            title,
            message: message.into(),
        }
    }
}

fn parse_bool(key: &str, val: &str) -> Result<bool, SetError> {
    match val {
        "true" | "on" | "1" => Ok(true),
        "false" | "off" | "0" => Ok(false),
        _ => Err(SetError::new(
            "Invalid value",
            format!("Expected true|false for '{key}', got '{val}'"),
        )),
    }
}

fn parse_num<T: std::str::FromStr>(key: &str, val: &str, expected: &str) -> Result<T, SetError> {
    val.parse::<T>().map_err(|_| {
        SetError::new(
            "Invalid number",
            format!("Expected {expected} for '{key}', got '{val}'"),
        )
    })
}

/// Parse and apply one `:set <key> <value...>` invocation to `raw` and `overrides`,
/// sanitizing once on success.
pub fn apply_set(
    raw: &mut ConfigFile,
    overrides: &mut WindowOverrides,
    key: &str,
    values: &[String],
) -> Result<SetOutcome, SetError> {
    let val = values.first().map(String::as_str).unwrap_or("");
    let mut out = SetOutcome::default();

    match key {
        "shader" => match val {
            "none" => {
                overrides.shader = Some(ShaderMode::None);
                out.persist_pane = true;
            }
            "dark" | "sepia" => {
                overrides.shader = Some(if val == "dark" {
                    ShaderMode::Dark
                } else {
                    ShaderMode::Sepia
                });
                out.persist_pane = true;
                out.ensure_visible_images = true;
            }
            _ => {
                return Err(SetError::new(
                    "Invalid shader",
                    format!("Expected none|dark|sepia, got '{val}'"),
                ));
            }
        },
        "preserve_images" => {
            let b = parse_bool(key, val)?;
            overrides.preserve_images = Some(b);
            out.persist_pane = true;
            out.ensure_visible_images = b;
        }
        "spread" => match val {
            "single" | "dual" => {
                overrides.spread = Some(if val == "single" {
                    SpreadMode::Single
                } else {
                    SpreadMode::Dual
                });
                out.reset_norm_x = true;
                out.persist_pane = true;
                out.schedule_active = true;
            }
            _ => {
                return Err(SetError::new(
                    "Invalid spread",
                    format!("Expected single|dual, got '{val}'"),
                ));
            }
        },
        "direction" => match val {
            "ltr" | "rtl" => {
                overrides.direction = Some(if val == "ltr" {
                    ReadingDirection::Ltr
                } else {
                    ReadingDirection::Rtl
                });
                out.reset_norm_x = true;
                out.persist_pane = true;
                out.schedule_active = true;
            }
            _ => {
                return Err(SetError::new(
                    "Invalid direction",
                    format!("Expected ltr|rtl, got '{val}'"),
                ));
            }
        },
        "scroll_mode" => match val {
            "continuous" | "paged" => {
                overrides.scroll_mode = Some(if val == "continuous" {
                    ScrollMode::Continuous
                } else {
                    ScrollMode::Paged
                });
                out.persist_pane = true;
                out.schedule_active = true;
            }
            _ => {
                return Err(SetError::new(
                    "Invalid scroll_mode",
                    format!("Expected continuous|paged, got '{val}'"),
                ));
            }
        },
        "spread_offset" => {
            overrides.spread_offset = Some(parse_bool(key, val)?);
            out.persist_pane = true;
            out.schedule_active = true;
        }
        "zen" | "zen_mode" => {
            out.set_zen = Some(parse_bool(key, val)?);
        }
        "smooth_scroll" => {
            let b = parse_bool(key, val)?;
            overrides.smooth_scroll = Some(b);
            out.stop_smooth_scroll = !b;
            out.persist_pane = true;
        }
        "auto_hide_cursor" => {
            raw.general.auto_hide_cursor = parse_bool(key, val)?;
        }
        "cursor_hide_delay_ms" => {
            raw.general.cursor_hide_delay_ms = parse_num(key, val, "integer")?;
        }
        "font_family" => {
            let family = values.join(" ");
            if !family.trim().is_empty() {
                raw.theme.font_family = family;
            }
        }
        "epub.font_family" => {
            raw.epub.font_family = values.join(" ").trim().to_owned();
            out.sync_epub_font = true;
        }
        "epub.enabled" => {
            raw.epub.enabled = parse_bool(key, val)?;
            out.sync_epub_font = true;
        }
        "epub.font_size"
        | "epub.page_width"
        | "epub.page_height"
        | "epub.margin"
        | "scroll_step_px"
        | "auto_scroll_speed_px"
        | "auto_scroll_step_px"
        | "zoom_step"
        | "wheel_zoom_step"
        | "half_page_ratio"
        | "wheel_scroll_px" => {
            let v: f32 = parse_num(key, val, "float")?;
            match key {
                "epub.font_size" => raw.epub.font_size = v,
                "epub.page_width" => raw.epub.page_width = v,
                "epub.page_height" => raw.epub.page_height = v,
                "epub.margin" => raw.epub.margin = v,
                "scroll_step_px" => raw.view.scroll_step_px = v,
                "auto_scroll_speed_px" => raw.view.auto_scroll_speed_px = v,
                "auto_scroll_step_px" => raw.view.auto_scroll_step_px = v,
                "zoom_step" => raw.view.zoom_step = v,
                "wheel_zoom_step" => raw.view.wheel_zoom_step = v,
                "half_page_ratio" => raw.view.half_page_ratio = v,
                _ => raw.view.wheel_scroll_px = v,
            }
            out.sync_scroll_step = true;
            out.reflow_epubs = key.starts_with("epub.");
        }
        "prefetch_pages" => {
            raw.render.prefetch_pages = parse_num(key, val, "integer")?;
        }
        "search.wrap" => {
            raw.search.wrap = parse_bool(key, val)?;
        }
        "search.whole_word" | "whole_word" => {
            let b = parse_bool(key, val)?;
            raw.search.whole_word = b;
            out.set_whole_word = Some(b);
        }
        "highlight_color" | "view.highlight_color" => {
            raw.view.highlight_color = HighlightColor::parse(val).ok_or_else(|| {
                SetError::new(
                    "Invalid highlight_color",
                    format!("Expected yellow|green|blue|red|purple, got '{val}'"),
                )
            })?;
        }
        "show_header" => {
            raw.view.show_header = parse_bool(key, val)?;
        }
        "show_statusline" => {
            raw.view.show_statusline = parse_bool(key, val)?;
        }
        "show_progress_bar" => {
            raw.view.show_progress_bar = parse_bool(key, val)?;
        }
        "crop_margins" => {
            let b = parse_bool(key, val)?;
            raw.view.crop_margins = b;
            overrides.crop_margins = Some(b);
            out.ensure_crop_text = b;
            out.persist_pane = true;
            out.schedule_all_and_stage = true;
        }
        "sync_scroll" => {
            let b = parse_bool(key, val)?;
            raw.view.sync_scroll = b;
            out.set_sync_scroll = Some(b);
        }
        "dict.ocr_pipe" => {
            raw.dict.ocr_pipe = val.trim().to_owned();
        }
        _ => {
            return Err(SetError::new(
                "Unknown option",
                format!("Unrecognized :set key '{key}'"),
            ));
        }
    }

    raw.sanitize();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_set_clamps_numbers_and_returns_typed_effects() {
        let mut raw = ConfigFile::default();
        let mut overrides = WindowOverrides::default();

        let out = apply_set(
            &mut raw,
            &mut overrides,
            "epub.font_size",
            &["9999".to_owned()],
        )
        .expect("epub.font_size");
        assert!(out.reflow_epubs);
        assert!(raw.epub.font_size < 9999.0);

        let out = apply_set(&mut raw, &mut overrides, "crop_margins", &["on".to_owned()])
            .expect("crop_margins");
        assert_eq!(overrides.crop_margins, Some(true));
        assert!(out.ensure_crop_text);
        assert!(out.schedule_all_and_stage);

        let err = apply_set(&mut raw, &mut overrides, "no_such_key", &["1".to_owned()])
            .expect_err("unknown key");
        assert_eq!(err.title, "Unknown option");
    }
}
