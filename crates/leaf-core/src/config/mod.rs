pub mod theme;
pub mod xdg;

use std::collections::BTreeMap;
use std::path::Path;

use globset::{GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::pane::{ReadingDirection, ScrollMode, ShaderMode, SpreadMode, ZoomMode};

pub use theme::{Base16ThemeRaw, RgbColor, ThemePalette};
pub use xdg::{XdgDirs, init_logging};

pub const DEFAULT_CONFIG_TOML: &str = include_str!("../../../../defaults/config.toml");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub which_key_delay_ms: u64,
    pub search_debounce_ms: u64,
    pub reload_debounce_ms: u64,
    pub hover_grace_ms: u64,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            which_key_delay_ms: 250,
            search_debounce_ms: 50,
            reload_debounce_ms: 200,
            hover_grace_ms: 250,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewConfig {
    pub scroll_mode: ScrollMode,
    pub zoom_mode: ZoomModeSetting,
    pub spread: SpreadMode,
    pub direction: ReadingDirection,
    pub spread_offset: bool,
    pub shader: ShaderMode,
    pub zen_mode: bool,
    pub scroll_step_px: f32,
    pub smooth_scroll: bool,
}

impl Default for ViewConfig {
    fn default() -> Self {
        Self {
            scroll_mode: ScrollMode::Continuous,
            zoom_mode: ZoomModeSetting::FitWidth,
            spread: SpreadMode::Single,
            direction: ReadingDirection::Ltr,
            spread_offset: false,
            shader: ShaderMode::None,
            zen_mode: false,
            scroll_step_px: 64.0,
            smooth_scroll: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomModeSetting {
    FitWidth,
    FitPage,
}

impl From<ZoomModeSetting> for ZoomMode {
    fn from(value: ZoomModeSetting) -> Self {
        match value {
            ZoomModeSetting::FitWidth => ZoomMode::FitWidth,
            ZoomModeSetting::FitPage => ZoomMode::FitPage,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EpubConfig {
    pub page_width: f32,
    pub page_height: f32,
    pub margin: f32,
    pub font_size: f32,
    pub line_height: f32,
    pub paragraph_spacing: f32,
}

impl Default for EpubConfig {
    fn default() -> Self {
        Self {
            page_width: 480.0,
            page_height: 680.0,
            margin: 36.0,
            font_size: 11.5,
            line_height: 1.55,
            paragraph_spacing: 0.5,
        }
    }
}

impl EpubConfig {
    pub fn build_user_css(&self) -> String {
        format!(
            "@page {{ margin: {margin}pt; }}\n\
             html, body {{\n\
               background-color: #ffffff !important;\n\
               color: #000000 !important;\n\
               line-height: {lh};\n\
             }}\n\
             p {{\n\
               margin-top: 0;\n\
               margin-bottom: {ps}em;\n\
             }}\n",
            margin = self.margin.max(0.0),
            lh = self.line_height.max(1.0),
            ps = self.paragraph_spacing.max(0.0),
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderConfig {
    pub worker_threads: usize,
    pub vram_budget_mb: usize,
    pub ram_budget_mb: usize,
    pub max_texture_edge: u32,
    pub prefetch_pages: usize,
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            worker_threads: 2,
            vram_budget_mb: 384,
            ram_budget_mb: 512,
            max_texture_edge: 2816,
            prefetch_pages: 12,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FontSizes {
    pub header_title: f32,
    pub header_chapter: f32,
    pub statusline: f32,
    pub float_footer: f32,
    pub which_key: f32,
    pub notify_title: f32,
    pub notify_body: f32,
    pub picker_prompt: f32,
    pub picker_label: f32,
    pub picker_marginalia: f32,
}

impl Default for FontSizes {
    fn default() -> Self {
        Self {
            header_title: 12.0,
            header_chapter: 11.5,
            statusline: 11.0,
            float_footer: 10.5,
            which_key: 12.0,
            notify_title: 12.0,
            notify_body: 11.5,
            picker_prompt: 14.5,
            picker_label: 13.0,
            picker_marginalia: 11.5,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub name: String,
    pub font_family: String,
    pub font_path: Option<String>,
    pub font_sizes: FontSizes,
    pub palette: Base16ThemeRaw,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            name: "base16_mono".to_owned(),
            font_family: "DejaVu Sans Mono".to_owned(),
            font_path: None,
            font_sizes: FontSizes::default(),
            palette: Base16ThemeRaw::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BindingValue {
    Command(String),
    Chain(Vec<String>),
    Detailed {
        #[serde(default)]
        cmd: Option<String>,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        chain: Vec<String>,
        #[serde(default)]
        desc: Option<String>,
        #[serde(default)]
        unbind: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct KeymapConfig {
    pub normal: BTreeMap<String, BindingValue>,
    pub magnify: BTreeMap<String, BindingValue>,
    pub library: BTreeMap<String, BindingValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryViewMode {
    #[default]
    Grid,
    List,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CalibreConfig {
    pub library_path: String,
    pub default_mode: LibraryViewMode,
    pub card_width: f32,
    pub format_priority: Vec<String>,
}

impl Default for CalibreConfig {
    fn default() -> Self {
        Self {
            library_path: String::new(),
            default_mode: LibraryViewMode::Grid,
            card_width: 160.0,
            format_priority: vec!["epub".to_owned(), "pdf".to_owned(), "cbz".to_owned()],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscordConfig {
    pub enabled: bool,
    pub client_id: String,
    pub hide_title: bool,
    pub show_library: bool,
    pub debounce_secs: u64,
    pub ignore_paths: Vec<String>,
}

impl Default for DiscordConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            client_id: String::new(),
            hide_title: false,
            show_library: false,
            debounce_secs: 15,
            ignore_paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsConfig {
    pub enabled: bool,
    pub statusline_eta: bool,
    pub ignore_paths: Vec<String>,
}

impl Default for AnalyticsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            statusline_eta: true,
            ignore_paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PipeConfig {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub title: Option<String>,
    pub output: Option<String>,
    pub region: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RuleConfig {
    pub pattern: String,
    pub scroll_mode: Option<ScrollMode>,
    pub zoom_mode: Option<ZoomModeSetting>,
    pub spread: Option<SpreadMode>,
    pub direction: Option<ReadingDirection>,
    pub spread_offset: Option<bool>,
    pub shader: Option<ShaderMode>,
    pub smooth_scroll: Option<bool>,
    pub discord_private: Option<bool>,
    pub analytics_ignore: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ConfigFile {
    pub general: GeneralConfig,
    pub view: ViewConfig,
    pub epub: EpubConfig,
    pub render: RenderConfig,
    pub theme: ThemeConfig,
    pub calibre: CalibreConfig,
    pub discord: DiscordConfig,
    pub analytics: AnalyticsConfig,
    pub keymap: KeymapConfig,
    pub chains: BTreeMap<String, Vec<String>>,
    pub pipes: BTreeMap<String, PipeConfig>,
    pub rules: Vec<RuleConfig>,
}

#[derive(Debug, Clone)]
pub struct CompiledRule {
    pub rule: RuleConfig,
    matcher: GlobMatcher,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneViewSettings {
    pub scroll_mode: ScrollMode,
    pub zoom_mode: ZoomMode,
    pub spread: SpreadMode,
    pub direction: ReadingDirection,
    pub spread_offset: bool,
    pub shader: ShaderMode,
    pub smooth_scroll: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowOverrides {
    pub scroll_mode: Option<ScrollMode>,
    pub zoom_mode: Option<ZoomMode>,
    pub spread: Option<SpreadMode>,
    pub direction: Option<ReadingDirection>,
    pub spread_offset: Option<bool>,
    pub shader: Option<ShaderMode>,
    pub smooth_scroll: Option<bool>,
}

impl PaneViewSettings {
    pub fn apply_overrides(self, overrides: WindowOverrides) -> Self {
        Self {
            scroll_mode: overrides.scroll_mode.unwrap_or(self.scroll_mode),
            zoom_mode: overrides.zoom_mode.unwrap_or(self.zoom_mode),
            spread: overrides.spread.unwrap_or(self.spread),
            direction: overrides.direction.unwrap_or(self.direction),
            spread_offset: overrides.spread_offset.unwrap_or(self.spread_offset),
            shader: overrides.shader.unwrap_or(self.shader),
            smooth_scroll: overrides.smooth_scroll.unwrap_or(self.smooth_scroll),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub raw: ConfigFile,
    pub palette: ThemePalette,
    pub compiled_rules: Vec<CompiledRule>,
    pub discord_ignore_set: GlobSet,
    pub analytics_ignore_set: GlobSet,
}

impl Default for Config {
    fn default() -> Self {
        Self::from_toml_str(None, None).expect("default embedded config must parse")
    }
}

impl Config {
    pub fn load_from_xdg(xdg: &XdgDirs) -> Result<Self> {
        let user_path = xdg.config_file();
        let user_str = if user_path.exists() {
            Some(std::fs::read_to_string(&user_path)?)
        } else {
            None
        };
        Self::from_toml_str(user_str.as_deref(), Some(&xdg.config_dir))
    }

    pub fn from_toml_str(user_toml: Option<&str>, config_dir: Option<&Path>) -> Result<Self> {
        let mut base_val: toml::Value = toml::from_str(DEFAULT_CONFIG_TOML)?;
        if let Some(user_str) = user_toml
            && !user_str.trim().is_empty()
        {
            let mut user_val: toml::Value = toml::from_str(user_str)?;
            // Support both `[keys.*]` and `[keymap.*]` table names.
            if let toml::Value::Table(ref mut user_tbl) = user_val
                && let Some(keys_val) = user_tbl.remove("keys")
            {
                let keymap_slot = user_tbl
                    .entry("keymap".to_owned())
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
                deep_merge_toml(keymap_slot, keys_val);
            }
            deep_merge_toml(&mut base_val, user_val);
        }

        let mut raw: ConfigFile = base_val.try_into()?;
        // Resolve palette: user overrides on top of defaults/themes/base16_mono.toml (or custom theme file).
        let mut palette_val: toml::Value = toml::from_str(theme::DEFAULT_BASE16_MONO_TOML)?;
        if let Some(dir) = config_dir {
            let custom_theme = dir.join("themes").join(format!("{}.toml", raw.theme.name));
            if custom_theme.exists()
                && let Ok(theme_str) = std::fs::read_to_string(&custom_theme)
                && let Ok(theme_toml) = toml::from_str::<toml::Value>(&theme_str)
            {
                deep_merge_toml(&mut palette_val, theme_toml);
            }
        }
        // Apply inline `[theme.palette]` if customized in config.toml.
        let default_palette_raw = Base16ThemeRaw::default();
        let user_palette_toml = toml::Value::try_from(&raw.theme.palette)?;
        let default_palette_toml = toml::Value::try_from(&default_palette_raw)?;
        if let (
            toml::Value::Table(mut merged),
            toml::Value::Table(user_t),
            toml::Value::Table(def_t),
        ) = (palette_val.clone(), user_palette_toml, default_palette_toml)
        {
            for (k, v) in user_t {
                if def_t.get(&k) != Some(&v) {
                    merged.insert(k, v);
                }
            }
            palette_val = toml::Value::Table(merged);
        }
        let palette_raw: Base16ThemeRaw = palette_val.try_into()?;
        raw.theme.palette = palette_raw.clone();
        let palette = ThemePalette::from_raw(&palette_raw);

        let mut compiled_rules = Vec::with_capacity(raw.rules.len());
        for rule in &raw.rules {
            let matcher = GlobBuilder::new(&rule.pattern)
                .case_insensitive(true)
                .build()?
                .compile_matcher();
            compiled_rules.push(CompiledRule {
                rule: rule.clone(),
                matcher,
            });
        }

        let discord_ignore_set = build_glob_set(&raw.discord.ignore_paths)?;
        let analytics_ignore_set = build_glob_set(&raw.analytics.ignore_paths)?;

        Ok(Self {
            raw,
            palette,
            compiled_rules,
            discord_ignore_set,
            analytics_ignore_set,
        })
    }

    pub fn is_discord_private(&self, path: &Path) -> bool {
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let full_str = path.to_string_lossy();
        if self.discord_ignore_set.is_match(file_name)
            || self.discord_ignore_set.is_match(full_str.as_ref())
        {
            return true;
        }
        self.compiled_rules.iter().any(|c| {
            (c.matcher.is_match(file_name) || c.matcher.is_match(full_str.as_ref()))
                && c.rule.discord_private == Some(true)
        })
    }

    pub fn is_analytics_ignored(&self, path: &Path) -> bool {
        if !self.raw.analytics.enabled {
            return true;
        }
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let full_str = path.to_string_lossy();
        if self.analytics_ignore_set.is_match(file_name)
            || self.analytics_ignore_set.is_match(full_str.as_ref())
        {
            return true;
        }
        self.compiled_rules.iter().any(|c| {
            (c.matcher.is_match(file_name) || c.matcher.is_match(full_str.as_ref()))
                && c.rule.analytics_ignore == Some(true)
        })
    }

    pub fn view_settings_for_path(&self, path: Option<&Path>) -> PaneViewSettings {
        let mut settings = PaneViewSettings {
            scroll_mode: self.raw.view.scroll_mode,
            zoom_mode: self.raw.view.zoom_mode.into(),
            spread: self.raw.view.spread,
            direction: self.raw.view.direction,
            spread_offset: self.raw.view.spread_offset,
            shader: self.raw.view.shader,
            smooth_scroll: self.raw.view.smooth_scroll,
        };

        let Some(path) = path else {
            return settings;
        };

        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let full_str = path.to_string_lossy();

        // First matching rule wins *per field*: a partial user [[rules]]
        // entry must not shadow the remaining fields of a later matching
        // built-in rule (e.g. the cbz paged/dual/rtl defaults). Keep
        // scanning until every field is set or rules are exhausted;
        // unset fields keep the global [view] defaults above.
        let mut scroll_mode = None;
        let mut zoom_mode = None;
        let mut spread = None;
        let mut direction = None;
        let mut spread_offset = None;
        let mut shader = None;
        let mut smooth_scroll = None;
        for compiled in &self.compiled_rules {
            if compiled.matcher.is_match(file_name) || compiled.matcher.is_match(full_str.as_ref())
            {
                let r = &compiled.rule;
                if scroll_mode.is_none() {
                    scroll_mode = r.scroll_mode;
                }
                if zoom_mode.is_none() {
                    zoom_mode = r.zoom_mode;
                }
                if spread.is_none() {
                    spread = r.spread;
                }
                if direction.is_none() {
                    direction = r.direction;
                }
                if spread_offset.is_none() {
                    spread_offset = r.spread_offset;
                }
                if shader.is_none() {
                    shader = r.shader;
                }
                if smooth_scroll.is_none() {
                    smooth_scroll = r.smooth_scroll;
                }
                if scroll_mode.is_some()
                    && zoom_mode.is_some()
                    && spread.is_some()
                    && direction.is_some()
                    && spread_offset.is_some()
                    && shader.is_some()
                    && smooth_scroll.is_some()
                {
                    break;
                }
            }
        }
        if let Some(v) = scroll_mode {
            settings.scroll_mode = v;
        }
        if let Some(v) = zoom_mode {
            settings.zoom_mode = v.into();
        }
        if let Some(v) = spread {
            settings.spread = v;
        }
        if let Some(v) = direction {
            settings.direction = v;
        }
        if let Some(v) = spread_offset {
            settings.spread_offset = v;
        }
        if let Some(v) = shader {
            settings.shader = v;
        }
        if let Some(v) = smooth_scroll {
            settings.smooth_scroll = v;
        }

        settings
    }
}

/// Deep-merge `overlay` into `base`:
/// - Tables merge recursively (removing keys mapped to `{ unbind = true }`).
/// - Arrays named `rules` prepend user rules ahead of built-in rules (`AGENTS.md` §2.6).
pub fn deep_merge_toml(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base_map), toml::Value::Table(overlay_map)) => {
            for (key, val) in overlay_map {
                if is_unbind(&val) {
                    base_map.remove(&key);
                    continue;
                }
                if key == "rules"
                    && let (Some(toml::Value::Array(base_arr)), toml::Value::Array(mut user_arr)) =
                        (base_map.get_mut(&key), val.clone())
                {
                    user_arr.append(base_arr);
                    *base_arr = user_arr;
                    continue;
                }
                match base_map.get_mut(&key) {
                    Some(existing) => deep_merge_toml(existing, val),
                    None => {
                        base_map.insert(key, val);
                    }
                }
            }
        }
        (base_slot, overlay_val) => {
            *base_slot = overlay_val;
        }
    }
}

fn build_glob_set(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let expanded = expand_glob_tilde(pat);
        let glob = GlobBuilder::new(&expanded).case_insensitive(true).build()?;
        builder.add(glob);
    }
    Ok(builder.build()?)
}

fn expand_glob_tilde(pat: &str) -> String {
    if let Some(rest) = pat.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return Path::new(&home).join(rest).to_string_lossy().into_owned();
    }
    pat.to_owned()
}

fn is_unbind(val: &toml::Value) -> bool {
    matches!(
        val,
        toml::Value::Table(map)
            if matches!(map.get("unbind"), Some(toml::Value::Boolean(true)))
    )
}
