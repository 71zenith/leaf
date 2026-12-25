use std::path::Path;
use std::sync::{Mutex, OnceLock};

use iced::font::{Family, Weight};
use iced::{Border, Color, Font};

use leaf_core::config::{FontSizes, RgbColor, ThemePalette};
use leaf_core::expand_tilde;

pub const DEFAULT_FONT_FAMILY: &str = "monospace";

pub fn intern_font_family(name: &str) -> &'static str {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(DEFAULT_FONT_FAMILY) {
        return DEFAULT_FONT_FAMILY;
    }
    static INTERNED: OnceLock<Mutex<Vec<&'static str>>> = OnceLock::new();
    let pool = INTERNED.get_or_init(|| Mutex::new(Vec::new()));
    let mut guard = pool.lock().expect("font interner poisoned");
    if let Some(&existing) = guard.iter().find(|&&s| s == trimmed) {
        return existing;
    }
    if guard.len() >= 64 {
        tracing::warn!(
            family = %trimmed,
            cap = 64,
            "font family interner cap reached; falling back to default"
        );
        return DEFAULT_FONT_FAMILY;
    }
    let leaked: &'static str = Box::leak(trimmed.to_owned().into_boxed_str());
    guard.push(leaked);
    leaked
}

pub struct SystemMonoFont {
    pub family: String,
    pub font_bytes: Vec<Vec<u8>>,
}

static SYSTEM_MONO_FAMILY: OnceLock<Option<String>> = OnceLock::new();

/// Return the cached system monospace family name resolved at startup (if any)
/// without spawning extra `fc-match` subprocesses or re-reading font files.
pub fn cached_system_mono_family() -> Option<&'static str> {
    SYSTEM_MONO_FAMILY.get().and_then(|opt| opt.as_deref())
}

/// Resolve the user's fontconfig `monospace` font (Regular + Bold) so
/// `theme.font_family = ""` never falls back to a broken/boxy fontdb guess.
pub fn resolve_system_monospace() -> Option<SystemMonoFont> {
    fn query(pattern: &str) -> Option<(String, Vec<u8>)> {
        let out = match std::process::Command::new("fc-match")
            .args(["-f", "%{family}\n%{file}\n", pattern])
            .output()
        {
            Ok(out) => out,
            Err(err) => {
                tracing::warn!(%err, pattern, "fc-match failed to spawn");
                return None;
            }
        };
        if !out.status.success() {
            tracing::warn!(status = %out.status, pattern, "fc-match exited with non-zero status");
            return None;
        }
        let text = match String::from_utf8(out.stdout) {
            Ok(text) => text,
            Err(err) => {
                tracing::warn!(%err, pattern, "fc-match output was not valid UTF-8");
                return None;
            }
        };
        let mut lines = text.lines();
        let family = lines.next()?.split(',').next()?.trim().to_owned();
        let file = lines.next()?.trim();
        if family.is_empty() || file.is_empty() {
            tracing::warn!(pattern, "fc-match returned empty family or file path");
            return None;
        }
        let bytes = match std::fs::read(file) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::warn!(%err, file, pattern, "failed to read font file reported by fc-match");
                return None;
            }
        };
        Some((family, bytes))
    }

    let (family, regular) = query("monospace")?;
    let _ = SYSTEM_MONO_FAMILY.set(Some(family.clone()));
    let mut font_bytes = vec![regular];
    if let Some((_, bold)) = query("monospace:weight=bold")
        && bold != font_bytes[0]
    {
        font_bytes.push(bold);
    }
    tracing::debug!(
        family = %family,
        faces = font_bytes.len(),
        "resolved system monospace font"
    );
    Some(SystemMonoFont { family, font_bytes })
}

pub fn font_for_family(family_name: &str, bold: bool) -> Font {
    let trimmed = family_name.trim();
    let family = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("monospace") {
        Family::Monospace
    } else {
        Family::Name(intern_font_family(trimmed))
    };
    Font {
        family,
        weight: if bold { Weight::Bold } else { Weight::Normal },
        stretch: iced::font::Stretch::Normal,
        style: iced::font::Style::Normal,
    }
}

pub const SPACING_XS: f32 = 4.0;
pub const SPACING_SM: f32 = 6.0;
pub const SPACING_MD: f32 = 10.0;
pub const SPACING_LG: f32 = 14.0;

#[inline]
pub fn to_iced_color(rgb: RgbColor) -> Color {
    Color::from_rgb(rgb.r, rgb.g, rgb.b)
}

/// Read a user-configured `theme.font_path`; empty or unreadable paths fall back
/// to the default font (unreadable ones also log a warning).
pub fn load_custom_font_bytes(font_path: &str) -> Option<Vec<u8>> {
    let trimmed = font_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = expand_tilde(Path::new(trimmed));
    match std::fs::read(&path) {
        Ok(bytes) => {
            tracing::debug!(path = %path.display(), bytes = bytes.len(), "loaded custom font bytes");
            Some(bytes)
        }
        Err(err) => {
            tracing::warn!(%err, path = %path.display(), "theme.font_path unreadable; using system monospace font");
            None
        }
    }
}

#[inline]
fn hairline_px(scale_factor: f32) -> f32 {
    1.0 / scale_factor.clamp(1.0, 3.0)
}

#[inline]
pub fn sharp_border(color: Color, width: f32) -> Border {
    Border {
        color,
        width,
        radius: 0.0.into(),
    }
}

pub fn build_iced_theme(palette: &ThemePalette) -> iced::Theme {
    iced::Theme::custom(
        palette.name.clone(),
        iced::theme::palette::Seed {
            background: to_iced_color(palette.base00),
            text: to_iced_color(palette.base05),
            primary: to_iced_color(palette.base0d),
            success: to_iced_color(palette.base0b),
            warning: to_iced_color(palette.base0a),
            danger: to_iced_color(palette.base08),
        },
    )
}

#[derive(Debug, Clone)]
pub struct UiTheme {
    pub palette: ThemePalette,
    pub font_family: String,
    pub sizes: FontSizes,
    pub scale_factor: f32,
}

impl UiTheme {
    pub fn hairline(&self) -> f32 {
        hairline_px(self.scale_factor)
    }

    pub fn font(&self) -> Font {
        font_for_family(&self.font_family, false)
    }

    pub fn bold_font(&self) -> Font {
        font_for_family(&self.font_family, true)
    }

    pub fn char_advance(&self, font_size_px: f32) -> f32 {
        (font_size_px * 0.62).max(4.0)
    }

    pub fn header_height(&self) -> f32 {
        (self.sizes.chrome * 1.9).round().max(22.0)
    }

    pub fn statusline_height(&self) -> f32 {
        (self.sizes.chrome * 1.95).round().max(20.0)
    }

    pub fn progress_bar_height(&self) -> f32 {
        // 2 physical px at any scale factor (hairline() == 1/scale_factor).
        2.0 * self.hairline()
    }

    pub fn picker_row_height(&self) -> f32 {
        (self.sizes.picker.max(self.sizes.picker_marginalia()) * 1.95)
            .round()
            .max(24.0)
    }

    pub fn float_header_height(&self) -> f32 {
        (self.sizes.overlay * 1.95).round().max(24.0)
    }

    /// Semantic background color for the currently selected row/card across
    /// Library, Page Map, Picker, and Quick Settings.
    pub fn selection_bg(&self) -> Color {
        to_iced_color(self.palette.border_strong)
    }
}
