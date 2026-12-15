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

const DEFAULT_CONFIG_TOML: &str = include_str!("../../../../defaults/config.toml");

/// The embedded defaults/config.toml parsed once as a TOML value.
/// Every config section's `Default` deserializes its subsection
/// from here, so the TOML file is the single place defaults are
/// written down (they used to be hand-copied into ~13 Default impls
/// and had already drifted from the file).
fn embedded_defaults_value() -> &'static toml::Value {
    static VALUE: std::sync::OnceLock<toml::Value> = std::sync::OnceLock::new();
    VALUE.get_or_init(|| {
        toml::from_str(DEFAULT_CONFIG_TOML).expect("embedded defaults/config.toml must parse")
    })
}

/// File name + full-path string a glob is tested against (rules and
/// ignore sets alike — the one place this matching glue lives).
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

/// Refill any delegated-section keys deleted by a field-level
/// `{unbind = true}` merge (or otherwise missing) from the embedded
/// defaults, so deserialization stays total. Sections are exactly
/// the ones whose `Default` delegates to `section_default`.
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
        &["analytics"],
        &["dict"],
        &["floats"],
        &["mouse"],
        &["welcome"],
        &["theme", "font_sizes"],
    ];
    for path in sections {
        fill(base, embedded, path);
    }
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
    pub which_key_delay_ms: u64,
    pub which_key_hide_delay_ms: u64,
    pub which_key_enabled: bool,
    pub toast_max_items: usize,
    pub reload_debounce_ms: u64,
    pub hover_grace_ms: u64,
    pub toast_duration_ms: u64,
    pub toast_error_duration_ms: u64,
    pub toast_position: ToastPosition,
    pub hint_chars: String,
    pub min_hint_image_pt: f32,
    pub fallback_viewport_width: f32,
    pub fallback_viewport_height: f32,
    pub visual_walk_cap: usize,
    pub visual_probe_cap: usize,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        section_default(&["general"])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewConfig {
    pub scroll_mode: ScrollMode,
    pub zoom_mode: ZoomMode,
    pub spread: SpreadMode,
    pub direction: ReadingDirection,
    pub spread_offset: bool,
    pub shader: ShaderMode,
    pub zen_mode: bool,
    pub scroll_step_px: f32,
    pub edge_scroll_px: f32,
    pub edge_scroll_ms: u64,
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
        section_default(&["view"])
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
pub struct SearchConfig {
    pub case_mode: SearchCaseMode,
    pub incremental: bool,
    pub wrap: bool,
    pub debounce_ms: u64,
    pub max_hits: usize,
}

impl Default for SearchConfig {
    fn default() -> Self {
        section_default(&["search"])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MagnifyConfig {
    pub default_zoom: f32,
    pub zoom_step: f32,
    pub width: f32,
    pub height: f32,
    pub nudge_px: f32,
    pub min_zoom: f32,
    pub max_zoom: f32,
    pub jitter_px: f32,
    pub box_min_width: f32,
    pub box_min_height: f32,
    pub box_max_width: f32,
    pub box_max_height: f32,
}

impl Default for MagnifyConfig {
    fn default() -> Self {
        section_default(&["magnify"])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickerConfig {
    pub live_preview: bool,
    pub visible_rows: usize,
    pub max_width: f32,
}

impl Default for PickerConfig {
    fn default() -> Self {
        section_default(&["picker"])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FloatsConfig {
    pub version_width: f32,
    pub version_height: f32,
    pub pipe_width: f32,
    pub pipe_height: f32,
    pub settings_width: f32,
    pub settings_height: f32,
    pub peek_link_width: f32,
    pub peek_link_height: f32,
    pub peek_footnote_width: f32,
    pub peek_footnote_height: f32,
    pub dict_list_width: f32,
    pub dict_list_height: f32,
}

impl Default for FloatsConfig {
    fn default() -> Self {
        section_default(&["floats"])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowConfig {
    pub width: f32,
    pub height: f32,
}

impl Default for WindowConfig {
    fn default() -> Self {
        section_default(&["window"])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EpubConfig {
    /// Master gate for leaf's EPUB overrides: when false, publisher
    /// CSS wins entirely (no font override, no injected user CSS).
    pub enabled: bool,
    /// Extra user CSS appended after the baseline (margin + paper)
    /// when enabled. Empty = baseline only.
    pub user_css: String,
    /// Reading-font override for EPUB layout: when non-empty, named
    /// font requests resolve to this family first (publisher stacks
    /// are still tried when it fails to load). Empty = publisher CSS.
    pub font_family: String,
    pub page_width: f32,
    pub page_height: f32,
    pub margin: f32,
    pub font_size: f32,
}

impl Default for EpubConfig {
    fn default() -> Self {
        section_default(&["epub"])
    }
}

impl EpubConfig {
    // Minimal user CSS (as in Zathura: publisher CSS otherwise wins).
    // Only the fixed-page margin and the white-paper baseline the dark
    // shader inverts from.
    pub fn build_user_css(&self) -> String {
        if !self.enabled {
            return String::new();
        }
        let baseline = format!(
            "@page {{ margin: {margin}pt; }}\n\
             html, body {{\
               background-color: #ffffff !important;\n\
               color: #000000 !important;\n\
             }}\n",
            margin = self.margin.max(0.0),
        );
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
    pub text_cache_pages: usize,
    pub link_cache_pages: usize,
    pub display_list_cache: usize,
    pub worker_doc_cache: usize,
    pub preopened_grace_secs: u64,
    pub worker_text_cache: usize,
    pub search_throttle_pages: u32,
    pub completion_capacity: usize,
    pub vram_budget_mb: usize,
    pub ram_budget_mb: usize,
    pub max_texture_edge: u32,
    pub prefetch_pages: usize,
    pub region_copy_dpi: u32,
    pub region_copy_max_edge: u32,
}

impl Default for RenderConfig {
    fn default() -> Self {
        section_default(&["render"])
    }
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
    /// Pointer travel (px) before a press becomes a drag.
    pub click_drag_px: f32,
    /// Double-click acceptance window (ms).
    pub double_click_ms: u64,
    /// Double-click maximum pointer travel (px).
    pub double_click_px: f32,
}

impl Default for MouseConfig {
    fn default() -> Self {
        section_default(&["mouse"])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
        section_default(&["theme", "font_sizes"])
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

/// TOML-owned `[theme]` scalars. Separate from `ThemeConfig` because
/// that struct's `#[serde(default)]` fills missing fields from its
/// own `Default` — delegating `Default` straight to `section_default`
/// would recurse forever on the palette/font_sizes fill.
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
    /// Keymap tokens displayed as shortcut hints on the welcome
    /// screen; labels resolve from the effective welcome keymap
    /// (global + welcome bindings), unbound tokens are skipped.
    pub shortcuts: Vec<String>,
}

impl Default for WelcomeConfig {
    fn default() -> Self {
        section_default(&["welcome"])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct KeymapConfig {
    /// Bindings merged under every mode trie (normal/welcome/library;
    /// not magnify). Mode-specific bindings with the same sequence
    /// override these. This is where the shared `SPC` leader block
    /// lives, defined once instead of per mode.
    pub global: BTreeMap<String, BindingValue>,
    /// Visual-mode token remaps: key token -> replacement token fed
    /// through the built-in visual key handler (find-target chars are
    /// taken literally, before remapping).
    pub visual_remap: BTreeMap<String, String>,
    /// Picker control bindings: canonical key token -> action name
    /// (next/prev/confirm/confirm-split/cancel/tab/clear-line/
    /// delete-word). Unmapped tokens keep built-in behavior.
    pub picker: BTreeMap<String, BindingValue>,
    /// Library filter-editing bindings: canonical token -> action
    /// name (confirm/cancel/backspace/delete-word/clear-line).
    pub filter: BTreeMap<String, BindingValue>,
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
pub struct CalibreConfig {
    pub library_path: String,
    pub default_mode: LibraryViewMode,
    pub card_width: f32,
    pub format_priority: Vec<String>,
}

impl Default for CalibreConfig {
    fn default() -> Self {
        section_default(&["calibre"])
    }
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

impl Default for DiscordConfig {
    fn default() -> Self {
        section_default(&["discord"])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyticsConfig {
    pub enabled: bool,
    pub statusline_eta: bool,
    pub ignore_paths: Vec<String>,
}

impl Default for AnalyticsConfig {
    fn default() -> Self {
        section_default(&["analytics"])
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
pub struct DictConfig {
    pub enabled: bool,
    pub scan_context_lines: usize,
    pub scan_modifier: DictScanModifier,
    pub max_phrase_words: usize,
    pub float_max_width: f32,
    pub float_max_height: f32,
}

impl Default for DictConfig {
    fn default() -> Self {
        section_default(&["dict"])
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
    pub zoom_mode: Option<ZoomMode>,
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
    pub mouse: MouseConfig,
    pub theme: ThemeConfig,
    pub calibre: CalibreConfig,
    pub discord: DiscordConfig,
    pub analytics: AnalyticsConfig,
    pub dict: DictConfig,
    pub floats: FloatsConfig,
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

impl ConfigFile {
    /// Clamp / reset non-finite (`NaN`/`inf`) or extreme numeric fields at config load
    /// so untrusted/typo values cannot poison scroll anchors, MuPDF layout, or sleep timers.
    pub fn sanitize(&mut self) {
        // Non-finite fallbacks come from the embedded defaults (the
        // single source in defaults/config.toml), never literals here.
        let defaults = ConfigFile::default();
        self.general.which_key_delay_ms = self.general.which_key_delay_ms.min(10_000);
        self.general.which_key_hide_delay_ms = self.general.which_key_hide_delay_ms.min(30_000);
        self.general.toast_max_items = self.general.toast_max_items.clamp(1, 20);
        self.general.reload_debounce_ms = self.general.reload_debounce_ms.clamp(50, 2000);
        self.general.hover_grace_ms = self.general.hover_grace_ms.min(10_000);
        self.general.toast_duration_ms = self.general.toast_duration_ms.clamp(250, 30_000);
        self.general.toast_error_duration_ms =
            self.general.toast_error_duration_ms.clamp(500, 60_000);
        if self.general.hint_chars.trim().chars().count() < 4 {
            self.general.hint_chars = defaults.general.hint_chars.clone();
        }
        self.general.min_hint_image_pt = clamp_finite(
            self.general.min_hint_image_pt,
            defaults.general.min_hint_image_pt,
            0.0,
            200.0,
        );
        self.general.fallback_viewport_width = clamp_finite(
            self.general.fallback_viewport_width,
            defaults.general.fallback_viewport_width,
            320.0,
            7680.0,
        );
        self.general.fallback_viewport_height = clamp_finite(
            self.general.fallback_viewport_height,
            defaults.general.fallback_viewport_height,
            240.0,
            4320.0,
        );
        self.general.visual_walk_cap = self.general.visual_walk_cap.clamp(1, 512);
        self.general.visual_probe_cap = self.general.visual_probe_cap.clamp(1, 1024);

        self.window.width = clamp_finite(self.window.width, defaults.window.width, 320.0, 7680.0);
        self.window.height =
            clamp_finite(self.window.height, defaults.window.height, 240.0, 4320.0);

        self.view.scroll_step_px = clamp_finite(
            self.view.scroll_step_px,
            defaults.view.scroll_step_px,
            1.0,
            2000.0,
        );
        self.view.edge_scroll_px = clamp_finite(
            self.view.edge_scroll_px,
            defaults.view.edge_scroll_px,
            0.0,
            200.0,
        );
        self.view.edge_scroll_ms = self.view.edge_scroll_ms.clamp(10, 500);
        self.view.wheel_scroll_px = clamp_finite(
            self.view.wheel_scroll_px,
            defaults.view.wheel_scroll_px,
            1.0,
            2000.0,
        );
        self.view.smooth_scroll_speed = clamp_finite(
            self.view.smooth_scroll_speed,
            defaults.view.smooth_scroll_speed,
            4.0,
            120.0,
        );
        self.view.half_page_ratio = clamp_finite(
            self.view.half_page_ratio,
            defaults.view.half_page_ratio,
            0.1,
            1.0,
        );
        self.view.zoom_step = clamp_finite(self.view.zoom_step, defaults.view.zoom_step, 1.01, 3.0);
        self.view.wheel_zoom_step = clamp_finite(
            self.view.wheel_zoom_step,
            defaults.view.wheel_zoom_step,
            1.01,
            3.0,
        );
        self.view.min_zoom = clamp_finite(self.view.min_zoom, defaults.view.min_zoom, 0.05, 1.0);
        self.view.max_zoom = clamp_finite(self.view.max_zoom, defaults.view.max_zoom, 1.5, 16.0);
        if self.view.max_zoom < self.view.min_zoom {
            self.view.max_zoom = (self.view.min_zoom * 2.0).max(1.5);
        }
        self.view.page_gap_px =
            clamp_finite(self.view.page_gap_px, defaults.view.page_gap_px, 0.0, 120.0);
        self.view.pane_padding_px = clamp_finite(
            self.view.pane_padding_px,
            defaults.view.pane_padding_px,
            0.0,
            200.0,
        );
        self.view.overscroll_ratio = clamp_finite(
            self.view.overscroll_ratio,
            defaults.view.overscroll_ratio,
            0.0,
            0.9,
        );

        self.search.debounce_ms = self.search.debounce_ms.min(10_000);
        self.search.max_hits = self.search.max_hits.clamp(50, 20_000);

        self.magnify.default_zoom = clamp_finite(
            self.magnify.default_zoom,
            defaults.magnify.default_zoom,
            1.5,
            6.0,
        );
        self.magnify.min_zoom =
            clamp_finite(self.magnify.min_zoom, defaults.magnify.min_zoom, 1.0, 4.0);
        self.magnify.max_zoom = clamp_finite(
            self.magnify.max_zoom,
            defaults.magnify.max_zoom,
            self.magnify.min_zoom.max(1.0),
            12.0,
        );
        self.magnify.jitter_px = clamp_finite(
            self.magnify.jitter_px,
            defaults.magnify.jitter_px,
            0.0,
            64.0,
        );
        self.magnify.default_zoom = clamp_finite(
            self.magnify.default_zoom,
            defaults.magnify.default_zoom,
            self.magnify.min_zoom,
            self.magnify.max_zoom,
        );
        self.magnify.zoom_step =
            clamp_finite(self.magnify.zoom_step, defaults.magnify.zoom_step, 0.1, 2.0);
        self.magnify.width = clamp_finite(self.magnify.width, defaults.magnify.width, 120.0, 900.0);
        self.magnify.height =
            clamp_finite(self.magnify.height, defaults.magnify.height, 80.0, 700.0);
        self.magnify.nudge_px =
            clamp_finite(self.magnify.nudge_px, defaults.magnify.nudge_px, 1.0, 200.0);
        self.magnify.box_min_width = clamp_finite(
            self.magnify.box_min_width,
            defaults.magnify.box_min_width,
            40.0,
            400.0,
        );
        self.magnify.box_min_height = clamp_finite(
            self.magnify.box_min_height,
            defaults.magnify.box_min_height,
            30.0,
            300.0,
        );
        self.magnify.box_max_width = clamp_finite(
            self.magnify.box_max_width,
            defaults.magnify.box_max_width,
            self.magnify.box_min_width,
            1600.0,
        );
        self.magnify.box_max_height = clamp_finite(
            self.magnify.box_max_height,
            defaults.magnify.box_max_height,
            self.magnify.box_min_height,
            1200.0,
        );

        self.picker.visible_rows = self.picker.visible_rows.clamp(4, 48);
        self.picker.max_width = clamp_finite(
            self.picker.max_width,
            defaults.picker.max_width,
            320.0,
            1600.0,
        );

        self.epub.font_family = self.epub.font_family.trim().to_owned();
        self.epub.page_width = clamp_finite(
            self.epub.page_width,
            defaults.epub.page_width,
            100.0,
            4000.0,
        );
        self.epub.page_height = clamp_finite(
            self.epub.page_height,
            defaults.epub.page_height,
            100.0,
            4000.0,
        );
        self.epub.margin = clamp_finite(self.epub.margin, defaults.epub.margin, 0.0, 200.0);
        self.epub.font_size =
            clamp_finite(self.epub.font_size, defaults.epub.font_size, 4.0, 128.0);

        self.mouse.click_drag_px = clamp_finite(
            self.mouse.click_drag_px,
            defaults.mouse.click_drag_px,
            0.5,
            50.0,
        );
        self.mouse.double_click_ms = self.mouse.double_click_ms.clamp(50, 2000);
        self.mouse.double_click_px = clamp_finite(
            self.mouse.double_click_px,
            defaults.mouse.double_click_px,
            0.5,
            50.0,
        );
        self.render.worker_threads = self.render.worker_threads.clamp(1, 4);
        self.render.text_cache_pages = self.render.text_cache_pages.clamp(16, 4096);
        self.render.link_cache_pages = self.render.link_cache_pages.clamp(16, 4096);
        self.render.display_list_cache = self.render.display_list_cache.clamp(1, 64);
        self.render.worker_doc_cache = self.render.worker_doc_cache.clamp(4, 256);
        self.render.worker_text_cache = self.render.worker_text_cache.clamp(64, 8192);
        self.render.search_throttle_pages = self.render.search_throttle_pages.clamp(1, 1024);
        self.render.completion_capacity = self.render.completion_capacity.clamp(4, 1024);
        self.render.max_texture_edge = self.render.max_texture_edge.clamp(2560, 3072);
        self.render.prefetch_pages = self.render.prefetch_pages.min(64);
        self.render.vram_budget_mb = self.render.vram_budget_mb.clamp(32, 8192);
        self.render.ram_budget_mb = self.render.ram_budget_mb.clamp(32, 8192);
        self.render.region_copy_dpi = self.render.region_copy_dpi.clamp(72, 600);
        self.render.region_copy_max_edge = self.render.region_copy_max_edge.clamp(200, 4096);

        self.calibre.card_width = clamp_finite(
            self.calibre.card_width,
            defaults.calibre.card_width,
            110.0,
            280.0,
        );
        self.discord.debounce_secs = self.discord.debounce_secs.clamp(1, 300);
        self.dict.max_phrase_words = self.dict.max_phrase_words.clamp(1, 8);
        self.dict.scan_context_lines = self.dict.scan_context_lines.min(8);
        self.dict.float_max_width = clamp_finite(
            self.dict.float_max_width,
            defaults.dict.float_max_width,
            220.0,
            1000.0,
        );
        self.dict.float_max_height = clamp_finite(
            self.dict.float_max_height,
            defaults.dict.float_max_height,
            160.0,
            900.0,
        );

        self.floats.version_width = clamp_finite(
            self.floats.version_width,
            defaults.floats.version_width,
            120.0,
            1200.0,
        );
        self.floats.version_height = clamp_finite(
            self.floats.version_height,
            defaults.floats.version_height,
            80.0,
            900.0,
        );
        self.floats.pipe_width = clamp_finite(
            self.floats.pipe_width,
            defaults.floats.pipe_width,
            120.0,
            1200.0,
        );
        self.floats.pipe_height = clamp_finite(
            self.floats.pipe_height,
            defaults.floats.pipe_height,
            80.0,
            900.0,
        );
        self.floats.settings_width = clamp_finite(
            self.floats.settings_width,
            defaults.floats.settings_width,
            120.0,
            1200.0,
        );
        self.floats.settings_height = clamp_finite(
            self.floats.settings_height,
            defaults.floats.settings_height,
            80.0,
            900.0,
        );
        self.floats.peek_link_width = clamp_finite(
            self.floats.peek_link_width,
            defaults.floats.peek_link_width,
            120.0,
            1200.0,
        );
        self.floats.peek_link_height = clamp_finite(
            self.floats.peek_link_height,
            defaults.floats.peek_link_height,
            80.0,
            900.0,
        );
        self.floats.peek_footnote_width = clamp_finite(
            self.floats.peek_footnote_width,
            defaults.floats.peek_footnote_width,
            120.0,
            1200.0,
        );
        self.floats.peek_footnote_height = clamp_finite(
            self.floats.peek_footnote_height,
            defaults.floats.peek_footnote_height,
            80.0,
            900.0,
        );
        self.floats.dict_list_width = clamp_finite(
            self.floats.dict_list_width,
            defaults.floats.dict_list_width,
            120.0,
            1200.0,
        );
        self.floats.dict_list_height = clamp_finite(
            self.floats.dict_list_height,
            defaults.floats.dict_list_height,
            80.0,
            900.0,
        );

        let font_sizes = &mut self.theme.font_sizes;
        let default_sizes = &defaults.theme.font_sizes;
        font_sizes.header_title = clamp_finite(
            font_sizes.header_title,
            default_sizes.header_title,
            6.0,
            64.0,
        );
        font_sizes.header_chapter = clamp_finite(
            font_sizes.header_chapter,
            default_sizes.header_chapter,
            6.0,
            64.0,
        );
        font_sizes.statusline =
            clamp_finite(font_sizes.statusline, default_sizes.statusline, 6.0, 64.0);
        font_sizes.float_footer = clamp_finite(
            font_sizes.float_footer,
            default_sizes.float_footer,
            6.0,
            64.0,
        );
        font_sizes.which_key =
            clamp_finite(font_sizes.which_key, default_sizes.which_key, 6.0, 64.0);
        font_sizes.notify_title = clamp_finite(
            font_sizes.notify_title,
            default_sizes.notify_title,
            6.0,
            64.0,
        );
        font_sizes.notify_body =
            clamp_finite(font_sizes.notify_body, default_sizes.notify_body, 6.0, 64.0);
        font_sizes.picker_prompt = clamp_finite(
            font_sizes.picker_prompt,
            default_sizes.picker_prompt,
            6.0,
            64.0,
        );
        font_sizes.picker_label = clamp_finite(
            font_sizes.picker_label,
            default_sizes.picker_label,
            6.0,
            64.0,
        );
        font_sizes.picker_marginalia = clamp_finite(
            font_sizes.picker_marginalia,
            default_sizes.picker_marginalia,
            6.0,
            64.0,
        );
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
        if let Some(user_str) = user_toml
            && !user_str.trim().is_empty()
        {
            let user_val: toml::Value = toml::from_str(user_str)?;
            if let Some(tbl) = user_val.as_table() {
                raw_user_palette = tbl
                    .get("theme")
                    .and_then(|v| v.as_table())
                    .and_then(|t| t.get("palette"))
                    .and_then(|p| p.as_table())
                    .cloned();
            }
            deep_merge_toml(&mut base_val, user_val);
            backfill_section_defaults(&mut base_val);
        }

        let mut raw: ConfigFile = base_val.try_into()?;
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

    /// First rule (in order) whose pattern matches `path` and whose
    /// `pick` yields a value — per-field rule resolution used by every
    /// rule consumer below. Patterns match the file name or the full
    /// path string; the match glue lives only here.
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
        // First matching rule that specifies the field wins (explicit
        // false whitelists against later rules AND the glob set); the
        // glob ignore set applies only when no rule specifies.
        if let Some(v) = self.first_rule_field(path, |r| r.discord_private) {
            return v;
        }
        glob_matches(&self.discord_ignore_set, path)
    }

    pub fn is_analytics_ignored(&self, path: &Path) -> bool {
        if !self.raw.analytics.enabled {
            return true;
        }
        if let Some(v) = self.first_rule_field(path, |r| r.analytics_ignore) {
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
            smooth_scroll: self.raw.view.smooth_scroll,
            scroll_step_px: self.raw.view.scroll_step_px,
        };

        let Some(path) = path else {
            return settings;
        };
        // First matching rule wins *per field*: a partial [[rules]]
        // entry must not shadow the remaining fields of later rules.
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
}

/// Deep-merge `overlay` into `base`:
/// - Tables merge recursively (removing keys mapped to `{ unbind = true }`).
/// - Arrays named `rules` prepend user rules ahead of built-in rules (`AGENTS.md` §2.6).
fn deep_merge_toml(base: &mut toml::Value, overlay: toml::Value) {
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
    for pattern in patterns {
        let expanded = expand_tilde(Path::new(pattern))
            .to_string_lossy()
            .into_owned();
        let glob = GlobBuilder::new(&expanded).case_insensitive(true).build()?;
        builder.add(glob);
    }
    Ok(builder.build()?)
}

/// Expand a leading `~` or `~/` against `$HOME` (the one tilde rule
/// used by paths, globs, and font paths alike).
pub fn expand_tilde(path: &Path) -> std::path::PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return Path::new(&home).join(rest);
        }
    } else if s == "~"
        && let Some(home) = std::env::var_os("HOME")
    {
        return Path::new(&home).to_path_buf();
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
#[cfg(test)]
mod defaults_tests {
    use super::*;

    /// Every delegated section Default must serialize back to exactly
    /// the embedded TOML subsection — this is the drift guard that
    /// keeps defaults/config.toml the single source of truth.
    fn assert_matches<T>(path: &[&str], value: &T)
    where
        T: Serialize,
    {
        let mut want = embedded_defaults_value().clone();
        for key in path {
            want = want.get(*key).expect("section present").clone();
        }
        let got = toml::Value::try_from(value).expect("section serializes");
        // TOML floats are f64; struct fields are f32 — compare after
        // f32-normalizing both sides so representation noise (0.1 vs
        // 0.10000000149011612) doesn't read as drift.
        fn normalize(v: &toml::Value) -> toml::Value {
            match v {
                toml::Value::Float(f) => toml::Value::Float((*f as f32) as f64),
                toml::Value::Array(a) => toml::Value::Array(a.iter().map(normalize).collect()),
                toml::Value::Table(t) => {
                    toml::Value::Table(t.iter().map(|(k, v)| (k.clone(), normalize(v))).collect())
                }
                other => other.clone(),
            }
        }
        assert_eq!(
            normalize(&got),
            normalize(&want),
            "section {path:?} default drifted from TOML"
        );
    }

    #[test]
    fn section_defaults_match_embedded_toml() {
        assert_matches(&["general"], &GeneralConfig::default());
        assert_matches(&["view"], &ViewConfig::default());
        assert_matches(&["search"], &SearchConfig::default());
        assert_matches(&["magnify"], &MagnifyConfig::default());
        assert_matches(&["picker"], &PickerConfig::default());
        assert_matches(&["window"], &WindowConfig::default());
        assert_matches(&["epub"], &EpubConfig::default());
        assert_matches(&["render"], &RenderConfig::default());
        assert_matches(&["calibre"], &CalibreConfig::default());
        assert_matches(&["discord"], &DiscordConfig::default());
        assert_matches(&["analytics"], &AnalyticsConfig::default());
        assert_matches(&["dict"], &DictConfig::default());
        assert_matches(&["floats"], &FloatsConfig::default());
        assert_matches(&["theme", "font_sizes"], &FontSizes::default());
        assert_matches(&["welcome"], &WelcomeConfig::default());
        assert_matches(&["mouse"], &MouseConfig::default());
        // ThemeConfig delegates to [theme]; palette/font_sizes fill
        // from their own defaults, so check the TOML-owned scalars.
        let theme = ThemeConfig::default();
        let embedded_theme = embedded_defaults_value()
            .get("theme")
            .expect("embedded [theme] section");
        assert_eq!(
            theme.name,
            embedded_theme["name"].as_str().expect("theme.name in TOML")
        );
        assert_eq!(
            theme.font_family,
            embedded_theme["font_family"]
                .as_str()
                .expect("theme.font_family in TOML")
        );
        assert_eq!(
            theme.font_path.as_deref(),
            embedded_theme["font_path"].as_str()
        );
    }

    #[test]
    fn unbind_of_mouse_and_welcome_keys_backfills_defaults() {
        // mouse/welcome delegate to section_default, so a key deleted
        // by `{unbind = true}` must refill from defaults, not error.
        let cfg = Config::from_toml_str(
            Some(
                "[mouse]\nclick_drag_px = { unbind = true }\n\
                  [welcome]\nmessage = { unbind = true }\n",
            ),
            None,
        )
        .expect("unbound delegated keys backfill");
        assert_eq!(
            cfg.raw.mouse.click_drag_px,
            MouseConfig::default().click_drag_px
        );
        assert_eq!(cfg.raw.welcome.message, WelcomeConfig::default().message);
    }

    #[test]
    fn non_finite_fallback_comes_from_toml_defaults() {
        let cfg = Config::from_toml_str(Some("[dict]\nfloat_max_width = inf\n"), None)
            .expect("inf parses, sanitize replaces it");
        assert_eq!(
            cfg.raw.dict.float_max_width,
            DictConfig::default().float_max_width
        );
    }

    #[test]
    fn toast_position_parses_corners_and_rejects_unknown() {
        assert_eq!(
            Config::default().raw.general.toast_position,
            ToastPosition::TopRight
        );
        for (toml_value, want) in [
            ("top-right", ToastPosition::TopRight),
            ("top-left", ToastPosition::TopLeft),
            ("bottom-right", ToastPosition::BottomRight),
            ("bottom-left", ToastPosition::BottomLeft),
        ] {
            let user = format!("[general]\ntoast_position = \"{toml_value}\"\n");
            let cfg = Config::from_toml_str(Some(&user), None).expect("corner parses");
            assert_eq!(cfg.raw.general.toast_position, want);
        }
        assert!(
            Config::from_toml_str(Some("[general]\ntoast_position = \"middle\"\n"), None).is_err()
        );
    }
}
