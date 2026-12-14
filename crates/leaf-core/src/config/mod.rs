pub mod theme;
pub mod xdg;

use std::collections::BTreeMap;
use std::path::Path;

use globset::{GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::pane::{ReadingDirection, ScrollMode, ShaderMode, SpreadMode, ZoomMode};

pub use theme::{Base16ThemeRaw, RgbColor, ThemePalette};
pub use xdg::{XdgDirs, init_logging, install_panic_hook, prune_old_logs};

pub const DEFAULT_CONFIG_TOML: &str = include_str!("../../../../defaults/config.toml");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub which_key_delay_ms: u64,
    pub search_debounce_ms: u64,
    pub reload_debounce_ms: u64,
    pub hover_grace_ms: u64,
    pub toast_duration_ms: u64,
    pub toast_error_duration_ms: u64,
    pub hint_chars: String,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            which_key_delay_ms: 250,
            search_debounce_ms: 50,
            reload_debounce_ms: 200,
            hover_grace_ms: 250,
            toast_duration_ms: 3500,
            toast_error_duration_ms: 5000,
            hint_chars: "asdfghjklweruiop".to_owned(),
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
    pub wheel_scroll_px: f32,
    pub smooth_scroll_speed: f32,
    pub half_page_ratio: f32,
    pub zoom_step: f32,
    pub wheel_zoom_step: f32,
    pub min_zoom: f32,
    pub max_zoom: f32,
    pub page_gap_px: f32,
    pub pane_padding_px: f32,
    pub overscroll_ratio: f32,
    pub show_header: bool,
    pub show_statusline: bool,
    pub show_progress_bar: bool,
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
            wheel_scroll_px: 48.0,
            smooth_scroll_speed: 22.0,
            half_page_ratio: 0.5,
            zoom_step: 1.15,
            wheel_zoom_step: 1.10,
            min_zoom: 0.10,
            max_zoom: 8.0,
            page_gap_px: 12.0,
            pane_padding_px: 24.0,
            overscroll_ratio: 0.35,
            show_header: true,
            show_statusline: true,
            show_progress_bar: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SearchCaseMode {
    #[default]
    Smart,
    Insensitive,
    Sensitive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    pub case_mode: SearchCaseMode,
    pub incremental: bool,
    pub wrap: bool,
    pub debounce_ms: u64,
    pub max_hits: usize,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            case_mode: SearchCaseMode::Smart,
            incremental: true,
            wrap: true,
            debounce_ms: 50,
            max_hits: 5_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MagnifyConfig {
    pub default_zoom: f32,
    pub zoom_step: f32,
    pub width: f32,
    pub height: f32,
    pub nudge_px: f32,
}

impl Default for MagnifyConfig {
    fn default() -> Self {
        Self {
            default_zoom: 3.0,
            zoom_step: 0.5,
            width: 280.0,
            height: 180.0,
            nudge_px: 24.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PickerConfig {
    pub visible_rows: usize,
    pub max_width: f32,
}

impl Default for PickerConfig {
    fn default() -> Self {
        Self {
            visible_rows: 18,
            max_width: 680.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowConfig {
    pub width: f32,
    pub height: f32,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 820.0,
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
    pub enabled: bool,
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
            enabled: true,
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
        if !self.enabled {
            return String::new();
        }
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
            header_title: 15.0,
            header_chapter: 14.5,
            statusline: 14.0,
            float_footer: 13.5,
            which_key: 15.0,
            notify_title: 15.0,
            notify_body: 14.5,
            picker_prompt: 17.5,
            picker_label: 16.0,
            picker_marginalia: 14.5,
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
    pub welcome: BTreeMap<String, BindingValue>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictScanModifier {
    #[default]
    Shift,
    Alt,
    Ctrl,
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DictConfig {
    pub enabled: bool,
    pub scan_modifier: DictScanModifier,
    pub max_phrase_words: usize,
    pub float_max_width: f32,
    pub float_max_height: f32,
}

impl Default for DictConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            scan_modifier: DictScanModifier::Shift,
            max_phrase_words: 4,
            float_max_width: 460.0,
            float_max_height: 360.0,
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
    pub zen_mode: Option<bool>,
    pub scroll_step_px: Option<f32>,
    pub discord_private: Option<bool>,
    pub analytics_ignore: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ConfigFile {
    pub general: GeneralConfig,
    pub window: WindowConfig,
    pub view: ViewConfig,
    pub search: SearchConfig,
    pub magnify: MagnifyConfig,
    pub picker: PickerConfig,
    pub epub: EpubConfig,
    pub render: RenderConfig,
    pub theme: ThemeConfig,
    pub calibre: CalibreConfig,
    pub discord: DiscordConfig,
    pub analytics: AnalyticsConfig,
    pub dict: DictConfig,
    pub keymap: KeymapConfig,
    pub chains: BTreeMap<String, Vec<String>>,
    pub pipes: BTreeMap<String, PipeConfig>,
    pub rules: Vec<RuleConfig>,
}

fn clamp_finite(val: f32, default: f32, min: f32, max: f32) -> f32 {
    if val.is_finite() {
        val.clamp(min, max)
    } else {
        default
    }
}

impl ConfigFile {
    /// Clamp / reset non-finite (`NaN`/`inf`) or extreme numeric fields at config load
    /// so untrusted/typo values cannot poison scroll anchors, MuPDF layout, or sleep timers.
    pub fn sanitize(&mut self) {
        self.general.which_key_delay_ms = self.general.which_key_delay_ms.min(10_000);
        self.general.search_debounce_ms = self.general.search_debounce_ms.min(10_000);
        self.general.reload_debounce_ms = self.general.reload_debounce_ms.min(10_000);
        self.general.hover_grace_ms = self.general.hover_grace_ms.min(10_000);
        self.general.toast_duration_ms = self.general.toast_duration_ms.clamp(250, 30_000);
        self.general.toast_error_duration_ms =
            self.general.toast_error_duration_ms.clamp(500, 60_000);
        if self.general.hint_chars.trim().chars().count() < 4 {
            self.general.hint_chars = "asdfghjklweruiop".to_owned();
        }

        self.window.width = clamp_finite(self.window.width, 1280.0, 320.0, 7680.0);
        self.window.height = clamp_finite(self.window.height, 820.0, 240.0, 4320.0);

        self.view.scroll_step_px = clamp_finite(self.view.scroll_step_px, 64.0, 1.0, 2000.0);
        self.view.wheel_scroll_px = clamp_finite(self.view.wheel_scroll_px, 48.0, 1.0, 2000.0);
        self.view.smooth_scroll_speed =
            clamp_finite(self.view.smooth_scroll_speed, 22.0, 4.0, 120.0);
        self.view.half_page_ratio = clamp_finite(self.view.half_page_ratio, 0.5, 0.1, 1.0);
        self.view.zoom_step = clamp_finite(self.view.zoom_step, 1.15, 1.01, 3.0);
        self.view.wheel_zoom_step = clamp_finite(self.view.wheel_zoom_step, 1.10, 1.01, 3.0);
        self.view.min_zoom = clamp_finite(self.view.min_zoom, 0.10, 0.05, 1.0);
        self.view.max_zoom = clamp_finite(self.view.max_zoom, 8.0, 1.5, 16.0);
        if self.view.max_zoom < self.view.min_zoom {
            self.view.max_zoom = (self.view.min_zoom * 2.0).max(1.5);
        }
        self.view.page_gap_px = clamp_finite(self.view.page_gap_px, 12.0, 0.0, 120.0);
        self.view.pane_padding_px = clamp_finite(self.view.pane_padding_px, 24.0, 0.0, 200.0);
        self.view.overscroll_ratio = clamp_finite(self.view.overscroll_ratio, 0.35, 0.0, 0.9);

        self.search.debounce_ms = self.search.debounce_ms.min(10_000);
        self.search.max_hits = self.search.max_hits.clamp(50, 20_000);

        self.magnify.default_zoom = clamp_finite(self.magnify.default_zoom, 3.0, 1.5, 6.0);
        self.magnify.zoom_step = clamp_finite(self.magnify.zoom_step, 0.5, 0.1, 2.0);
        self.magnify.width = clamp_finite(self.magnify.width, 280.0, 120.0, 900.0);
        self.magnify.height = clamp_finite(self.magnify.height, 180.0, 80.0, 700.0);
        self.magnify.nudge_px = clamp_finite(self.magnify.nudge_px, 24.0, 1.0, 200.0);

        self.picker.visible_rows = self.picker.visible_rows.clamp(4, 48);
        self.picker.max_width = clamp_finite(self.picker.max_width, 680.0, 320.0, 1600.0);

        self.epub.page_width = clamp_finite(self.epub.page_width, 480.0, 100.0, 4000.0);
        self.epub.page_height = clamp_finite(self.epub.page_height, 680.0, 100.0, 4000.0);
        self.epub.margin = clamp_finite(self.epub.margin, 36.0, 0.0, 200.0);
        self.epub.font_size = clamp_finite(self.epub.font_size, 11.5, 4.0, 128.0);
        self.epub.line_height = clamp_finite(self.epub.line_height, 1.55, 0.8, 4.0);
        self.epub.paragraph_spacing = clamp_finite(self.epub.paragraph_spacing, 0.5, 0.0, 8.0);

        self.render.worker_threads = self.render.worker_threads.clamp(1, 4);
        self.render.max_texture_edge = self.render.max_texture_edge.clamp(2560, 3072);
        self.render.prefetch_pages = self.render.prefetch_pages.min(64);
        self.render.vram_budget_mb = self.render.vram_budget_mb.clamp(32, 8192);
        self.render.ram_budget_mb = self.render.ram_budget_mb.clamp(32, 8192);

        self.calibre.card_width = clamp_finite(self.calibre.card_width, 160.0, 100.0, 320.0);
        self.discord.debounce_secs = self.discord.debounce_secs.clamp(1, 300);
        self.dict.max_phrase_words = self.dict.max_phrase_words.clamp(1, 8);
        self.dict.float_max_width = clamp_finite(self.dict.float_max_width, 460.0, 220.0, 1000.0);
        self.dict.float_max_height = clamp_finite(self.dict.float_max_height, 360.0, 160.0, 900.0);

        let fs = &mut self.theme.font_sizes;
        fs.header_title = clamp_finite(fs.header_title, 15.0, 6.0, 64.0);
        fs.header_chapter = clamp_finite(fs.header_chapter, 14.5, 6.0, 64.0);
        fs.statusline = clamp_finite(fs.statusline, 14.0, 6.0, 64.0);
        fs.float_footer = clamp_finite(fs.float_footer, 13.5, 6.0, 64.0);
        fs.which_key = clamp_finite(fs.which_key, 15.0, 6.0, 64.0);
        fs.notify_title = clamp_finite(fs.notify_title, 15.0, 6.0, 64.0);
        fs.notify_body = clamp_finite(fs.notify_body, 14.5, 6.0, 64.0);
        fs.picker_prompt = clamp_finite(fs.picker_prompt, 17.5, 6.0, 64.0);
        fs.picker_label = clamp_finite(fs.picker_label, 16.0, 6.0, 64.0);
        fs.picker_marginalia = clamp_finite(fs.picker_marginalia, 14.5, 6.0, 64.0);
    }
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
    pub scroll_step_px: f32,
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
            scroll_step_px: self.scroll_step_px,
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
        let mut raw_user_palette: Option<toml::map::Map<String, toml::Value>> = None;
        let mut user_set_general_debounce = false;
        let mut user_set_search_debounce = false;
        if let Some(user_str) = user_toml
            && !user_str.trim().is_empty()
        {
            let mut user_val: toml::Value = toml::from_str(user_str)?;
            if let Some(tbl) = user_val.as_table() {
                raw_user_palette = tbl
                    .get("theme")
                    .and_then(|v| v.as_table())
                    .and_then(|t| t.get("palette"))
                    .and_then(|p| p.as_table())
                    .cloned();
                user_set_general_debounce = tbl
                    .get("general")
                    .and_then(|v| v.as_table())
                    .is_some_and(|g| g.contains_key("search_debounce_ms"));
                user_set_search_debounce = tbl
                    .get("search")
                    .and_then(|v| v.as_table())
                    .is_some_and(|s| s.contains_key("debounce_ms"));
            }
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
        if user_set_general_debounce && !user_set_search_debounce {
            raw.search.debounce_ms = raw.general.search_debounce_ms;
        } else if user_set_search_debounce && !user_set_general_debounce {
            raw.general.search_debounce_ms = raw.search.debounce_ms;
        }
        raw.sanitize();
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
        // Apply explicit `[theme.palette]` entries from user's config.toml verbatim,
        // even if a color matches `base16_mono` defaults (overriding custom theme files cleanly).
        if let (Some(user_pal), toml::Value::Table(mut merged)) =
            (raw_user_palette, palette_val.clone())
        {
            for (k, v) in user_pal {
                merged.insert(k, v);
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
            scroll_step_px: self.raw.view.scroll_step_px,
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
        let mut scroll_step_px = None;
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
                if scroll_step_px.is_none() {
                    scroll_step_px = r
                        .scroll_step_px
                        .map(|v| clamp_finite(v, settings.scroll_step_px, 1.0, 2000.0));
                }
                if scroll_mode.is_some()
                    && zoom_mode.is_some()
                    && spread.is_some()
                    && direction.is_some()
                    && spread_offset.is_some()
                    && shader.is_some()
                    && smooth_scroll.is_some()
                    && scroll_step_px.is_some()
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
        if let Some(v) = scroll_step_px {
            settings.scroll_step_px = v;
        }

        settings
    }

    pub fn zen_override_for_path(&self, path: Option<&Path>) -> Option<bool> {
        let path = path?;
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let full_str = path.to_string_lossy();
        for compiled in &self.compiled_rules {
            if (compiled.matcher.is_match(file_name)
                || compiled.matcher.is_match(full_str.as_ref()))
                && let Some(zen) = compiled.rule.zen_mode
            {
                return Some(zen);
            }
        }
        None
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
