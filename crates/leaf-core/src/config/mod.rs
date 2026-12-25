pub mod theme;
pub mod xdg;

mod sanitize;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::Path;

use globset::{GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::pane::{ReadingDirection, ScrollMode, ShaderMode, SpreadMode, ZoomMode};

pub use theme::{Base16ThemeRaw, RgbColor, ThemePalette};
pub use xdg::{
    XdgDirs, init_logging, init_logging_with_options, install_panic_hook, prune_old_logs,
};

pub(crate) const DEFAULT_CONFIG_TOML: &str = include_str!("../../../../defaults/config.toml");

/// `defaults/config.toml` parsed once; section defaults read from here so the
/// TOML file stays the single source of defaults.
fn embedded_defaults_value() -> &'static toml::Value {
    static VALUE: std::sync::OnceLock<toml::Value> = std::sync::OnceLock::new();
    VALUE.get_or_init(|| {
        toml::from_str(DEFAULT_CONFIG_TOML).expect("embedded defaults/config.toml must parse")
    })
}

/// File name + full path a glob is tested against; the one place this glue lives.
fn path_match_targets(path: &Path) -> (&str, String) {
    (
        path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
        path.to_string_lossy().into_owned(),
    )
}

/// True when any glob in `set` matches the file name or full path.
fn glob_matches(set: &GlobSet, path: &Path) -> bool {
    let (file_name, full_path) = path_match_targets(path);
    set.is_match(file_name) || set.is_match(&full_path)
}

/// Refill delegated-section keys deleted by `{unbind = true}` (or otherwise
/// missing) from embedded defaults so deserialization stays total.
fn backfill_section_defaults(base: &mut toml::Value) {
    fn fill(dst: &mut toml::Value, src: &toml::Value, path: &[&str]) {
        if path.is_empty() {
            if let (Some(dst_map), Some(src_map)) = (dst.as_table_mut(), src.as_table()) {
                for (k, v) in src_map {
                    dst_map.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            return;
        }
        if let (Some(d), Some(s)) = (dst.get_mut(path[0]), src.get(path[0])) {
            fill(d, s, &path[1..]);
        }
    }
    let embedded = embedded_defaults_value();
    let sections: &[&[&str]] = &[
        &["general"],
        &["view"],
        &["search"],
        &["magnify"],
        &["picker"],
        &["window"],
        &["epub"],
        &["render"],
        &["calibre"],
        &["discord"],
        &["session"],
        &["dict"],
        &["tts"],
        &["mouse"],
        &["welcome"],
        &["theme", "font_sizes"],
    ];
    for path in sections {
        fill(base, embedded, path);
    }
}

/// Internal tuning constants kept out of `defaults/config.toml`.
pub mod constants {
    // General timings, fallbacks, and safety caps.
    pub const RELOAD_DEBOUNCE_MS: u64 = 200;
    pub const HOVER_GRACE_MS: u64 = 250;
    pub const TOAST_DURATION_MS: u64 = 3500;
    pub const TOAST_ERROR_DURATION_MS: u64 = 5000;
    pub const TOAST_MAX_ITEMS: usize = 5;
    pub const MIN_HINT_IMAGE_PT: f32 = 16.0;
    pub const FALLBACK_VIEWPORT_WIDTH: f32 = 800.0;
    pub const FALLBACK_VIEWPORT_HEIGHT: f32 = 600.0;
    pub const VISUAL_WALK_CAP: usize = 64;
    pub const VISUAL_PROBE_CAP: usize = 128;

    // View physics and layout metrics.
    pub const EDGE_SCROLL_PX: f32 = 28.0;
    pub const EDGE_SCROLL_MS: u64 = 50;
    pub const SMOOTH_SCROLL_SPEED: f32 = 22.0;

    // Search engine internals.
    pub const SEARCH_DEBOUNCE_MS: u64 = 50;
    pub const SEARCH_MAX_HITS: usize = 5000;

    // Magnifier limits and jitter guard.
    pub const MAGNIFY_MIN_ZOOM: f32 = 1.5;
    pub const MAGNIFY_MAX_ZOOM: f32 = 6.0;
    pub const MAGNIFY_JITTER_PX: f32 = 8.0;
    pub const MAGNIFY_BOX_MIN_WIDTH: f32 = 140.0;
    pub const MAGNIFY_BOX_MIN_HEIGHT: f32 = 90.0;
    pub const MAGNIFY_BOX_MAX_WIDTH: f32 = 720.0;
    pub const MAGNIFY_BOX_MAX_HEIGHT: f32 = 540.0;

    // Picker layout.
    pub const PICKER_VISIBLE_ROWS: usize = 18;
    pub const PICKER_MAX_WIDTH: f32 = 840.0;

    // Render pool and cache sizing.
    pub const TEXT_CACHE_PAGES: usize = 64;
    pub const LINK_CACHE_PAGES: usize = 128;
    pub const DISPLAY_LIST_CACHE: usize = 8;
    pub const WORKER_DOC_CACHE: usize = 24;
    pub const PREOPENED_GRACE_SECS: u64 = 30;
    pub const WORKER_TEXT_CACHE: usize = 512;
    pub const SEARCH_THROTTLE_PAGES: u32 = 32;
    pub const COMPLETION_CAPACITY: usize = 32;
    pub const MAX_TEXTURE_EDGE: u32 = 2816;
    pub const REGION_COPY_DPI: u32 = 300;
    pub const REGION_COPY_MAX_EDGE: u32 = 1600;
    pub const MEASURE_MAX_PAGES: usize = 128;
    pub const MEASURE_ANCHOR_WINDOW: usize = 16;

    // Mouse gesture thresholds.
    pub const CLICK_DRAG_PX: f32 = 4.0;
    pub const DOUBLE_CLICK_MS: u64 = 380;
    pub const DOUBLE_CLICK_PX: f32 = 6.0;
    pub const EDGE_STEP_RATIO: f32 = 0.12;

    // Dictionary context and float bounds.
    pub const DICT_SCAN_CONTEXT_LINES: usize = 1;
    pub const DICT_FLOAT_MAX_WIDTH: f32 = 560.0;
    pub const DICT_FLOAT_MAX_HEIGHT: f32 = 360.0;

    // TTS fixed-layout header/footer margin bands and synthesis tuning.
    pub const TTS_HEADER_MARGIN: f32 = 0.08;
    pub const TTS_FOOTER_MARGIN: f32 = 0.08;
    pub const TTS_PAUSE_MS: u64 = 140;
    pub const TTS_CLAUSE_SPLIT_CHARS: usize = 160;
    pub const TTS_PREFETCH_SENTENCES: usize = 3;

    // Float card preferred sizes and fallback anchor rects.
    pub const FLOAT_VERSION_WIDTH: f32 = 420.0;
    pub const FLOAT_VERSION_HEIGHT: f32 = 140.0;
    pub const FLOAT_PIPE_WIDTH: f32 = 520.0;
    pub const FLOAT_PIPE_HEIGHT: f32 = 360.0;
    pub const FLOAT_SETTINGS_WIDTH: f32 = 340.0;
    pub const FLOAT_SETTINGS_HEIGHT: f32 = 690.0;
    pub const FLOAT_PEEK_LINK_WIDTH: f32 = 420.0;
    pub const FLOAT_PEEK_LINK_HEIGHT: f32 = 240.0;
    pub const FLOAT_PEEK_FOOTNOTE_WIDTH: f32 = 440.0;
    pub const FLOAT_PEEK_FOOTNOTE_HEIGHT: f32 = 240.0;
    pub const FLOAT_PEEK_ANCHOR_WIDTH: f32 = 140.0;
    pub const FLOAT_PEEK_ANCHOR_HEIGHT: f32 = 18.0;
    pub const FLOAT_HOVER_ANCHOR_WIDTH: f32 = 20.0;
    pub const FLOAT_HOVER_ANCHOR_HEIGHT: f32 = 16.0;
    pub const FLOAT_DICT_ANCHOR_WIDTH: f32 = 48.0;
    pub const FLOAT_DICT_ANCHOR_HEIGHT: f32 = 16.0;
}

fn section_default<T>(path: &[&str]) -> T
where
    T: serde::de::DeserializeOwned,
{
    let mut v = embedded_defaults_value();
    for key in path {
        v = v
            .get(*key)
            .unwrap_or_else(|| panic!("embedded defaults missing section {path:?}"));
    }
    v.clone()
        .try_into()
        .unwrap_or_else(|e| panic!("embedded defaults section {path:?} must deserialize: {e}"))
}

/// Screen corner toast notifications anchor to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToastPosition {
    #[default]
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneralConfig {
    pub restore_session: bool,
    pub hint_chars: String,
    pub which_key_enabled: bool,
    pub which_key_delay_ms: u64,
    pub toast_position: ToastPosition,
    pub ipc: bool,
}

macro_rules! impl_section_defaults {
    ($($ty:ty => $path:expr),+ $(,)?) => {
        $(
            impl Default for $ty {
                fn default() -> Self {
                    section_default($path)
                }
            }
        )+
    };
}

impl_section_defaults! {
    GeneralConfig => &["general"],
    ViewConfig => &["view"],
    SearchConfig => &["search"],
    MagnifyConfig => &["magnify"],
    PageMapConfig => &["page_map"],
    PickerConfig => &["picker"],
    WindowConfig => &["window"],
    EpubConfig => &["epub"],
    RenderConfig => &["render"],
    MouseConfig => &["mouse"],
    FontSizes => &["theme", "font_sizes"],
    WelcomeConfig => &["welcome"],
    CalibreConfig => &["calibre"],
    DiscordConfig => &["discord"],
    SessionConfig => &["session"],
    DictConfig => &["dict"],
    TtsConfig => &["tts"],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewConfig {
    pub scroll_mode: ScrollMode,
    pub zoom_mode: ZoomMode,
    pub spread: SpreadMode,
    pub direction: ReadingDirection,
    pub spread_offset: bool,
    pub crop_margins: bool,
    pub sync_scroll: bool,
    pub shader: ShaderMode,
    pub preserve_images: bool,
    pub highlight_color: crate::highlights::HighlightColor,
    pub zen_mode: bool,
    pub show_header: bool,
    pub show_statusline: bool,
    pub show_progress_bar: bool,
    pub smooth_scroll: bool,
    pub scroll_step_px: f32,
    pub wheel_scroll_px: f32,
    pub half_page_ratio: f32,
    pub zoom_step: f32,
    pub wheel_zoom_step: f32,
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
pub struct SearchConfig {
    pub case_mode: SearchCaseMode,
    pub whole_word: bool,
    pub wrap: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MagnifyConfig {
    pub default_zoom: f32,
    pub zoom_step: f32,
    pub width: f32,
    pub height: f32,
    pub nudge_px: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageMapConfig {
    pub card_width: f32,
    pub gap: f32,
    pub padding: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickerConfig {
    pub live_preview: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowConfig {
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EpubConfig {
    /// Master gate for EPUB overrides: when false, publisher CSS wins (no font or CSS injection).
    pub enabled: bool,
    /// Extra user CSS appended after the baseline (margin + paper); empty = baseline only.
    pub user_css: String,
    /// Reading-font override: named requests try this family first, then the
    /// publisher stack if it fails to load. Empty = publisher CSS.
    pub font_family: String,
    pub page_width: f32,
    pub page_height: f32,
    pub margin: f32,
    pub font_size: f32,
}

impl EpubConfig {
    // Minimal user CSS (as in Zathura): publisher CSS otherwise wins. Only the
    // fixed-page margin and the white-paper baseline the dark shader inverts.
    pub fn build_user_css(&self) -> String {
        if !self.enabled {
            return String::new();
        }
        let mut baseline = format!(
            "@page {{ margin: {margin}pt; }}\n\
             html, body {{\
               background-color: #ffffff !important;\n\
               color: #000000 !important;\n\
             }}\n",
            margin = self.margin.max(0.0),
        );
        let family = self.font_family.trim();
        if !family.is_empty() {
            let escaped = family.replace('\\', "\\\\").replace('"', "\\\"");
            baseline.push_str(&format!(
                "body, p, div, span, li, td, th, blockquote, h1, h2, h3, h4, h5, h6 {{\n\
                   font-family: \"{escaped}\" !important;\n\
                 }}\n"
            ));
        }
        if self.user_css.trim().is_empty() {
            baseline
        } else {
            format!("{baseline}\n{}", self.user_css)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderConfig {
    pub worker_threads: usize,
    pub vram_budget_mb: usize,
    pub ram_budget_mb: usize,
    pub prefetch_pages: usize,
}

/// What a mouse button does on a document pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseClickAction {
    /// Follow the link under the cursor (yank-inside-selection first
    /// on right-click; peek fallback on middle-click yank mode).
    #[default]
    Follow,
    /// Peek the link/image (middle-click behavior by default).
    Peek,
    /// Yank the active selection.
    Yank,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MouseConfig {
    /// Right-click action on a document pane.
    pub right_click: MouseClickAction,
    /// Middle-click action on a document pane.
    pub middle_click: MouseClickAction,
    /// Plain (non-drag) click exits magnify mode.
    pub magnify_click_exit: bool,
}

/// Grouped UI font sizes (px); roles derive minor offsets so hierarchy survives scaling.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FontSizes {
    /// Header title, header chapter, and statusline.
    pub chrome: f32,
    /// Picker prompt and row labels (marginalia derived at `-2px`).
    pub picker: f32,
    /// Which-key popup and float body text (toast titles derived at `+1px`).
    pub overlay: f32,
    /// Float footers and toast bodies.
    pub caption: f32,
}

impl FontSizes {
    pub fn picker_marginalia(&self) -> f32 {
        (self.picker - 2.0).max(6.0)
    }

    pub fn notify_title(&self) -> f32 {
        (self.overlay + 1.0).min(64.0)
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

/// TOML-owned `[theme]` scalars. `ThemeConfig` cannot delegate `Default` to
/// `section_default`: its `#[serde(default)]` fill would recurse forever.
#[derive(Debug, Deserialize)]
struct ThemeScalars {
    name: String,
    font_family: String,
    font_path: Option<String>,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        let scalars: ThemeScalars = section_default(&["theme"]);
        Self {
            name: scalars.name,
            font_family: scalars.font_family,
            font_path: scalars.font_path,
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
        desc: Option<String>,
        #[serde(default)]
        unbind: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WelcomeConfig {
    /// Greeting prefix shown before the username (empty = username only).
    pub message: String,
    pub show_username: bool,
    /// Keymap tokens shown as welcome-screen hints; labels resolve from the
    /// effective welcome keymap (global + welcome), unbound tokens are skipped.
    pub shortcuts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct KeymapConfig {
    /// Bindings merged under every mode trie except magnify; same-sequence mode
    /// bindings override these. The shared `SPC` leader block lives here.
    pub global: BTreeMap<String, BindingValue>,
    /// Visual-mode token remaps fed through the built-in visual key handler;
    /// find-target chars are taken literally, before remapping.
    pub visual_remap: BTreeMap<String, String>,
    /// Picker/library-filter controls: canonical key token -> action name
    /// (next/prev/confirm/...); unmapped tokens keep built-in behavior.
    pub picker: BTreeMap<String, BindingValue>,
    pub normal: BTreeMap<String, BindingValue>,
    pub welcome: BTreeMap<String, BindingValue>,
    pub magnify: BTreeMap<String, BindingValue>,
    pub page_map: BTreeMap<String, BindingValue>,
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
pub struct CalibreConfig {
    pub library_path: String,
    pub default_mode: LibraryViewMode,
    pub card_width: f32,
    pub format_priority: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscordConfig {
    pub enabled: bool,
    pub client_id: String,
    pub hide_title: bool,
    pub show_library: bool,
    pub debounce_secs: u64,
    pub ignore_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfig {
    pub enabled: bool,
    pub statusline_eta: bool,
    pub ignore_paths: Vec<String>,
}

/// Alias for callers still using the `[analytics]` config name.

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
pub struct TtsConfig {
    pub enabled: bool,
    pub model_dir: String,
    pub voice: String,
    pub speed: f32,
    pub volume: f32,
    pub auto_scroll: bool,
    pub skip_headers_footers: bool,
    pub stop_at_chapter_end: bool,
    pub default_sleep_minutes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DictConfig {
    pub enabled: bool,
    pub scan_modifier: DictScanModifier,
    pub max_phrase_words: usize,
    pub ocr_pipe: String,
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
    pub zoom_mode: Option<ZoomMode>,
    pub spread: Option<SpreadMode>,
    pub direction: Option<ReadingDirection>,
    pub spread_offset: Option<bool>,
    pub shader: Option<ShaderMode>,
    pub smooth_scroll: Option<bool>,
    pub zen_mode: Option<bool>,
    pub crop_margins: Option<bool>,
    pub sync_scroll: Option<bool>,
    pub scroll_step_px: Option<f32>,
    pub discord_private: Option<bool>,
    pub session_ignore: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ConfigFile {
    pub general: GeneralConfig,
    pub window: WindowConfig,
    pub view: ViewConfig,
    pub search: SearchConfig,
    pub magnify: MagnifyConfig,
    pub page_map: PageMapConfig,
    pub picker: PickerConfig,
    pub epub: EpubConfig,
    pub render: RenderConfig,
    pub mouse: MouseConfig,
    pub theme: ThemeConfig,
    pub calibre: CalibreConfig,
    pub discord: DiscordConfig,
    pub session: SessionConfig,
    pub dict: DictConfig,
    pub tts: TtsConfig,
    pub welcome: WelcomeConfig,
    pub keymap: KeymapConfig,
    pub chains: BTreeMap<String, Vec<String>>,
    pub pipes: BTreeMap<String, PipeConfig>,
    pub rules: Vec<RuleConfig>,
}

fn clamp_finite(value: f32, default: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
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
    pub preserve_images: bool,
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
    pub preserve_images: Option<bool>,
    pub smooth_scroll: Option<bool>,
    pub crop_margins: Option<bool>,
    /// Last spoken `(page_idx, sentence_idx)` for resuming TTS on the same book.
    pub tts_pos: Option<(u32, u32)>,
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
            preserve_images: overrides.preserve_images.unwrap_or(self.preserve_images),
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
            tracing::info!(path = %user_path.display(), "loading user config");
            Some(std::fs::read_to_string(&user_path)?)
        } else {
            tracing::debug!(path = %user_path.display(), "no user config found; using embedded defaults");
            None
        };
        Self::from_toml_str(user_str.as_deref(), Some(&xdg.config_dir))
    }

    pub fn load_from_path(path: &Path) -> Result<Self> {
        tracing::info!(path = %path.display(), "loading config from path");
        let user_str = std::fs::read_to_string(path)?;
        Self::from_toml_str(Some(&user_str), path.parent())
    }

    pub fn from_toml_str(user_toml: Option<&str>, config_dir: Option<&Path>) -> Result<Self> {
        let mut base_val: toml::Value = toml::from_str(DEFAULT_CONFIG_TOML)?;
        let mut raw_user_palette: Option<toml::map::Map<String, toml::Value>> = None;
        if let Some(user_str) = user_toml
            && !user_str.trim().is_empty()
        {
            let mut user_val: toml::Value = toml::from_str(user_str)?;
            if let Some(theme_tbl) = user_val
                .as_table_mut()
                .and_then(|t| t.get_mut("theme"))
                .and_then(|v| v.as_table_mut())
            {
                // Strip partial `[theme.palette]` before `try_into()` so it merges over the base theme.
                raw_user_palette = theme_tbl
                    .remove("palette")
                    .and_then(|p| p.as_table().cloned());
            }
            deep_merge_toml(&mut base_val, user_val);
            backfill_section_defaults(&mut base_val);
        }

        let mut raw: ConfigFile = base_val.try_into()?;
        raw.sanitize();
        // Resolve palette: user overrides on top of built-in theme preset (or custom theme file).
        let mut palette_val: toml::Value = toml::from_str(
            theme::builtin_theme_toml(&raw.theme.name).unwrap_or(theme::DEFAULT_BASE16_MONO_TOML),
        )?;
        if let Some(dir) = config_dir {
            let custom_theme = dir.join("themes").join(format!("{}.toml", raw.theme.name));
            if custom_theme.exists() {
                match std::fs::read_to_string(&custom_theme) {
                    Ok(theme_str) => match toml::from_str::<toml::Value>(&theme_str) {
                        Ok(theme_toml) => {
                            tracing::debug!(path = %custom_theme.display(), "merged custom theme file");
                            deep_merge_toml(&mut palette_val, theme_toml);
                        }
                        Err(e) => {
                            tracing::warn!(path = %custom_theme.display(), %e, "failed to parse custom theme file");
                        }
                    },
                    Err(e) => {
                        tracing::warn!(path = %custom_theme.display(), %e, "failed to read custom theme file");
                    }
                }
            }
        }
        // Explicit `[theme.palette]` entries apply verbatim over built-in and custom theme files.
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
            let expanded = expand_tilde(Path::new(&rule.pattern));
            let matcher = GlobBuilder::new(&expanded.to_string_lossy())
                .case_insensitive(true)
                .build()?
                .compile_matcher();
            compiled_rules.push(CompiledRule {
                rule: rule.clone(),
                matcher,
            });
        }

        let discord_ignore_set = build_glob_set(&raw.discord.ignore_paths)?;
        let analytics_ignore_set = build_glob_set(&raw.session.ignore_paths)?;

        tracing::debug!(
            theme = %raw.theme.name,
            rules = raw.rules.len(),
            has_user_toml = user_toml.is_some_and(|s| !s.trim().is_empty()),
            "config loaded"
        );

        Ok(Self {
            raw,
            palette,
            compiled_rules,
            discord_ignore_set,
            analytics_ignore_set,
        })
    }

    /// First rule matching `path` whose `pick` yields a value: per-field rule
    /// resolution for every consumer below. Match glue lives only here.
    fn first_rule_field<T>(
        &self,
        path: &Path,
        pick: impl Fn(&RuleConfig) -> Option<T>,
    ) -> Option<T> {
        let (file_name, full_path) = path_match_targets(path);
        self.compiled_rules.iter().find_map(|c| {
            if c.matcher.is_match(file_name) || c.matcher.is_match(&full_path) {
                pick(&c.rule)
            } else {
                None
            }
        })
    }

    pub fn is_discord_private(&self, path: &Path) -> bool {
        // First matching rule that specifies the field wins (explicit false
        // whitelists against later rules and the glob set); globs apply only otherwise.
        if let Some(v) = self.first_rule_field(path, |r| r.discord_private) {
            return v;
        }
        glob_matches(&self.discord_ignore_set, path)
    }

    pub fn is_analytics_ignored(&self, path: &Path) -> bool {
        if !self.raw.session.enabled {
            return true;
        }
        if let Some(v) = self.first_rule_field(path, |r| r.session_ignore) {
            return v;
        }
        glob_matches(&self.analytics_ignore_set, path)
    }

    pub fn view_settings_for_path(&self, path: Option<&Path>) -> PaneViewSettings {
        let mut settings = PaneViewSettings {
            scroll_mode: self.raw.view.scroll_mode,
            zoom_mode: self.raw.view.zoom_mode,
            spread: self.raw.view.spread,
            direction: self.raw.view.direction,
            spread_offset: self.raw.view.spread_offset,
            shader: self.raw.view.shader,
            preserve_images: self.raw.view.preserve_images,
            smooth_scroll: self.raw.view.smooth_scroll,
            scroll_step_px: self.raw.view.scroll_step_px,
        };

        let Some(path) = path else {
            return settings;
        };
        // First matching rule wins per field: a partial [[rules]] entry must not shadow later rules.
        if let Some(v) = self.first_rule_field(path, |r| r.scroll_mode) {
            settings.scroll_mode = v;
        }
        if let Some(v) = self.first_rule_field(path, |r| r.zoom_mode) {
            settings.zoom_mode = v;
        }
        if let Some(v) = self.first_rule_field(path, |r| r.spread) {
            settings.spread = v;
        }
        if let Some(v) = self.first_rule_field(path, |r| r.direction) {
            settings.direction = v;
        }
        if let Some(v) = self.first_rule_field(path, |r| r.spread_offset) {
            settings.spread_offset = v;
        }
        if let Some(v) = self.first_rule_field(path, |r| r.shader) {
            settings.shader = v;
        }
        if let Some(v) = self.first_rule_field(path, |r| r.smooth_scroll) {
            settings.smooth_scroll = v;
        }
        if let Some(v) = self.first_rule_field(path, |r| r.scroll_step_px) {
            settings.scroll_step_px = clamp_finite(v, settings.scroll_step_px, 1.0, 2000.0);
        }
        settings
    }

    pub fn zen_override_for_path(&self, path: Option<&Path>) -> Option<bool> {
        self.first_rule_field(path?, |r| r.zen_mode)
    }

    pub fn crop_margins_override_for_path(&self, path: Option<&Path>) -> Option<bool> {
        self.first_rule_field(path?, |r| r.crop_margins)
    }

    pub fn sync_scroll_override_for_path(&self, path: Option<&Path>) -> Option<bool> {
        self.first_rule_field(path?, |r| r.sync_scroll)
    }
}

/// Deep-merge `overlay` into `base`: tables merge recursively (dropping keys
/// mapped to `{ unbind = true }`), and `rules` arrays prepend user rules.
fn deep_merge_toml(base: &mut toml::Value, overlay: toml::Value) {
    deep_merge_toml_at(base, overlay, false, false);
}

fn deep_merge_toml_at(
    base: &mut toml::Value,
    overlay: toml::Value,
    in_keymap: bool,
    preserve_unbind: bool,
) {
    match (base, overlay) {
        (toml::Value::Table(base_map), toml::Value::Table(overlay_map)) => {
            for (key, val) in overlay_map {
                if is_unbind(&val) {
                    if preserve_unbind {
                        base_map.insert(key, val);
                    } else {
                        base_map.remove(&key);
                    }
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
                let child_in_keymap = key == "keymap";
                let child_preserve_unbind = in_keymap && key != "global";
                match base_map.get_mut(&key) {
                    Some(existing) => {
                        deep_merge_toml_at(existing, val, child_in_keymap, child_preserve_unbind);
                    }
                    None => {
                        let mut empty = toml::Value::Table(toml::map::Map::new());
                        if child_preserve_unbind && val.is_table() {
                            deep_merge_toml_at(&mut empty, val, false, true);
                            base_map.insert(key, empty);
                        } else {
                            base_map.insert(key, val);
                        }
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
    for pattern in patterns {
        let expanded = expand_tilde(Path::new(pattern))
            .to_string_lossy()
            .into_owned();
        let glob = GlobBuilder::new(&expanded).case_insensitive(true).build()?;
        builder.add(glob);
    }
    Ok(builder.build()?)
}

/// Expand a leading `~` or `~/` against `$HOME`; the one tilde rule for all paths.
pub fn expand_tilde(path: &Path) -> std::path::PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return Path::new(&home).join(rest);
        }
        tracing::warn!(path = %path.display(), "HOME unset; cannot expand tilde");
    } else if s == "~" {
        if let Some(home) = std::env::var_os("HOME") {
            return Path::new(&home).to_path_buf();
        }
        tracing::warn!(path = %path.display(), "HOME unset; cannot expand tilde");
    }
    path.to_path_buf()
}

fn is_unbind(val: &toml::Value) -> bool {
    matches!(
        val,
        toml::Value::Table(map)
            if matches!(map.get("unbind"), Some(toml::Value::Boolean(true)))
    )
}
