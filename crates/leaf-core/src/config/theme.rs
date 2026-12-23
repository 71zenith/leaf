use serde::{Deserialize, Serialize};

pub const DEFAULT_BASE16_MONO_TOML: &str =
    include_str!("../../../../defaults/themes/base16_mono.toml");
pub const BUILTIN_THEME_NAMES: &[&str] = &["base16_mono", "base16_light", "gruvbox_dark", "nord"];

pub fn builtin_theme_toml(name: &str) -> Option<&'static str> {
    match name {
        "base16_mono" => Some(DEFAULT_BASE16_MONO_TOML),
        "base16_light" => Some(include_str!(
            "../../../../defaults/themes/base16_light.toml"
        )),
        "gruvbox_dark" => Some(include_str!(
            "../../../../defaults/themes/gruvbox_dark.toml"
        )),
        "nord" => Some(include_str!("../../../../defaults/themes/nord.toml")),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RgbColor {
    pub r: f32,
    pub g: f32,
    pub b: f32,
}

impl RgbColor {
    pub const fn from_rgb8(r: u8, g: u8, b: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
        }
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        let hex = hex.strip_prefix('#').unwrap_or(hex).trim();
        // Validate by chars, never byte-slice: a 6-byte string such as
        // "€abc" (2-byte '€' + 3 ASCII) must fall back, not panic.
        let mut chars = ['\0'; 6];
        let mut count = 0usize;
        for ch in hex.chars() {
            if count >= 6 || !ch.is_ascii_hexdigit() {
                return None;
            }
            chars[count] = ch;
            count += 1;
        }
        if count != 6 {
            return None;
        }
        let pair = |i: usize| -> Option<u8> {
            let s: String = chars[i..i + 2].iter().collect();
            u8::from_str_radix(&s, 16).ok()
        };
        let r = pair(0)?;
        let g = pair(2)?;
        let b = pair(4)?;
        Some(Self::from_rgb8(r, g, b))
    }

    pub const fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, 1.0]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Base16ThemeRaw {
    pub name: String,
    pub base00: String,
    pub base01: String,
    pub base02: String,
    pub base03: String,
    pub base04: String,
    pub base05: String,
    pub base06: String,
    pub base07: String,
    pub base08: String,
    pub base09: String,
    #[serde(rename = "base0A")]
    pub base0a: String,
    #[serde(rename = "base0B")]
    pub base0b: String,
    #[serde(rename = "base0C")]
    pub base0c: String,
    #[serde(rename = "base0D")]
    pub base0d: String,
    #[serde(rename = "base0E")]
    pub base0e: String,
    #[serde(rename = "base0F")]
    pub base0f: String,
    pub border_strong: String,
    pub page_frame: String,
    pub dark_paper: String,
    pub sepia_paper: String,
    pub sepia_ink: String,
}

impl Default for Base16ThemeRaw {
    fn default() -> Self {
        // The embedded theme file is the single source of palette
        // defaults (same pattern as config sections); a parse failure
        // here is a broken shipped file, not a runtime condition.
        toml::from_str(DEFAULT_BASE16_MONO_TOML)
            .expect("embedded base16_mono.toml must deserialize into Base16ThemeRaw")
    }
}

#[derive(Debug, Clone)]
pub struct ThemePalette {
    pub name: String,
    pub base00: RgbColor,
    pub base01: RgbColor,
    pub base02: RgbColor,
    pub base03: RgbColor,
    pub base04: RgbColor,
    pub base05: RgbColor,
    pub base06: RgbColor,
    pub base07: RgbColor,
    pub base08: RgbColor,
    pub base09: RgbColor,
    pub base0a: RgbColor,
    pub base0b: RgbColor,
    pub base0c: RgbColor,
    pub base0d: RgbColor,
    pub base0e: RgbColor,
    pub base0f: RgbColor,
    pub border_strong: RgbColor,
    pub page_frame: RgbColor,
    pub dark_paper: RgbColor,
    pub sepia_paper: RgbColor,
    pub sepia_ink: RgbColor,
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self::from_raw(&Base16ThemeRaw::default())
    }
}

impl ThemePalette {
    pub fn from_raw(raw: &Base16ThemeRaw) -> Self {
        let d = Base16ThemeRaw::default();
        let parse = |s: &str, fb: &str| {
            RgbColor::from_hex(s)
                .or_else(|| RgbColor::from_hex(fb))
                .unwrap_or(RgbColor::from_rgb8(0x14, 0x14, 0x14))
        };
        Self {
            name: raw.name.clone(),
            base00: parse(&raw.base00, &d.base00),
            base01: parse(&raw.base01, &d.base01),
            base02: parse(&raw.base02, &d.base02),
            base03: parse(&raw.base03, &d.base03),
            base04: parse(&raw.base04, &d.base04),
            base05: parse(&raw.base05, &d.base05),
            base06: parse(&raw.base06, &d.base06),
            base07: parse(&raw.base07, &d.base07),
            base08: parse(&raw.base08, &d.base08),
            base09: parse(&raw.base09, &d.base09),
            base0a: parse(&raw.base0a, &d.base0a),
            base0b: parse(&raw.base0b, &d.base0b),
            base0c: parse(&raw.base0c, &d.base0c),
            base0d: parse(&raw.base0d, &d.base0d),
            base0e: parse(&raw.base0e, &d.base0e),
            base0f: parse(&raw.base0f, &d.base0f),
            border_strong: parse(&raw.border_strong, &d.border_strong),
            page_frame: parse(&raw.page_frame, &d.page_frame),
            dark_paper: parse(&raw.dark_paper, &d.dark_paper),
            sepia_paper: parse(&raw.sepia_paper, &d.sepia_paper),
            sepia_ink: parse(&raw.sepia_ink, &d.sepia_ink),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_valid() {
        let c = RgbColor::from_hex("#0c0c0c").expect("valid hex");
        assert_eq!(c, RgbColor::from_rgb8(0x0c, 0x0c, 0x0c));
        let c = RgbColor::from_hex("FF8800").expect("valid hex without '#'");
        assert_eq!(c, RgbColor::from_rgb8(0xff, 0x88, 0x00));
    }

    #[test]
    fn hex_multibyte_does_not_panic() {
        // 6 bytes but only 4 chars; byte-slicing [0..2] used to panic.
        assert_eq!(RgbColor::from_hex("€abc"), None);
        assert_eq!(RgbColor::from_hex("#€abc"), None);
    }

    #[test]
    fn default_matches_embedded_theme_toml() {
        let parsed: Base16ThemeRaw =
            toml::from_str(DEFAULT_BASE16_MONO_TOML).expect("embedded theme parses");
        assert_eq!(
            toml::Value::try_from(Base16ThemeRaw::default()).unwrap(),
            toml::Value::try_from(parsed).unwrap(),
            "Base16ThemeRaw::default drifted from base16_mono.toml"
        );
    }

    #[test]
    fn hex_short_long_and_non_hex_rejected() {
        assert_eq!(RgbColor::from_hex("abc"), None);
        assert_eq!(RgbColor::from_hex("aabbccd"), None);
        assert_eq!(RgbColor::from_hex("gggggg"), None);
        assert_eq!(RgbColor::from_hex(""), None);
    }
}
