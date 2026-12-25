mod ex;

use std::collections::HashMap;
use std::path::PathBuf;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatcherConfig, Matcher, Utf32Str};

use crate::bookmarks::BookmarkEntry;
use crate::buffer::{Buffer, BufferId};
use crate::command::{CommandInvocation, CommandRegistry};
use crate::config::Config;
use crate::pane::ScrollAnchor;
use crate::search::SearchHit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerSource {
    Commands { ex: bool },
    Buffers,
    Toc,
    Annotations,
    Search { backward: bool },
    Yanks,
    TtsVoices,
    Dicts,
    Workspaces,
    Themes,
    Keymaps,
    Library,
    Password,
}

impl PickerSource {
    pub fn masks_query(self) -> bool {
        matches!(self, PickerSource::Password)
    }

    pub fn is_search(self) -> bool {
        matches!(self, PickerSource::Search { .. })
    }

    pub fn is_search_backward(self) -> bool {
        matches!(self, PickerSource::Search { backward: true })
    }

    pub fn title(self) -> &'static str {
        match self {
            PickerSource::Commands { ex: false } => "Commands",
            PickerSource::Commands { ex: true } => "Ex Command",
            PickerSource::Buffers => "Buffers",
            PickerSource::Toc => "Table of Contents",
            PickerSource::Annotations => "Annotations",
            PickerSource::Search { backward: false } => "Search",
            PickerSource::Search { backward: true } => "Search Backward",
            PickerSource::Yanks => "Yank Ring",
            PickerSource::TtsVoices => "TTS Voices",
            PickerSource::Dicts => "Dictionaries (RET toggle · C-RET remove)",
            PickerSource::Workspaces => "Workspaces (RET load · C-RET delete)",
            PickerSource::Themes => "Themes",
            PickerSource::Keymaps => "Keymaps",
            PickerSource::Library => "Library Search",
            PickerSource::Password => "Encrypted Document",
        }
    }

    /// Query input placeholder naming what this picker actually matches.
    pub fn query_placeholder(self) -> &'static str {
        match self {
            PickerSource::Commands { ex: false } => "command name",
            PickerSource::Commands { ex: true } => "ex command",
            PickerSource::Buffers => "buffer or recent file",
            PickerSource::Toc => "chapter title",
            PickerSource::Annotations => "bookmark or highlight",
            PickerSource::Search { .. } => "text to find",
            PickerSource::Yanks => "yanked text",
            PickerSource::TtsVoices => "voice preset",
            PickerSource::Dicts => "dictionary title",
            PickerSource::Workspaces => "workspace name",
            PickerSource::Themes => "theme name",
            PickerSource::Keymaps => "key, command, or description",
            PickerSource::Library => "book title, author, series, or format",
            PickerSource::Password => "password",
        }
    }

    /// Empty-list message: names the missing thing on an empty query, else no matches.
    pub fn empty_text(self, has_query: bool) -> &'static str {
        match self {
            PickerSource::Commands { .. } => {
                if has_query {
                    "No matching commands"
                } else {
                    "No commands"
                }
            }
            PickerSource::Buffers => {
                if has_query {
                    "No matching buffers or recent files"
                } else {
                    "No buffers or recent files"
                }
            }
            PickerSource::Toc => {
                if has_query {
                    "No matching chapters"
                } else {
                    "No chapters in this document"
                }
            }
            PickerSource::Annotations => {
                if has_query {
                    "No matching annotations"
                } else {
                    "No bookmarks or highlights yet"
                }
            }
            PickerSource::Search { .. } => "No matches",
            PickerSource::Yanks => {
                if has_query {
                    "No matching yanks"
                } else {
                    "Yank ring is empty"
                }
            }
            PickerSource::TtsVoices => {
                if has_query {
                    "No matching voices"
                } else {
                    "No voices available"
                }
            }
            PickerSource::Dicts => {
                if has_query {
                    "No matching dictionaries"
                } else {
                    "No dictionaries installed (:dict.import <zip>)"
                }
            }
            PickerSource::Workspaces => {
                if has_query {
                    "No matching workspaces"
                } else {
                    "No saved workspaces (:workspace.save <name>)"
                }
            }
            PickerSource::Themes => {
                if has_query {
                    "No matching themes"
                } else {
                    "No themes found"
                }
            }
            PickerSource::Keymaps => {
                if has_query {
                    "No matching keymaps"
                } else {
                    "No keymaps configured"
                }
            }
            PickerSource::Library => {
                if has_query {
                    "No matching books"
                } else {
                    "No books in library"
                }
            }
            PickerSource::Password => "Enter password",
        }
    }

    pub fn prompt_prefix(self) -> &'static str {
        match self {
            PickerSource::Commands { ex: true } => ":",
            PickerSource::Search { backward: false } | PickerSource::Library => "/",
            PickerSource::Search { backward: true } => "?",
            _ => "> ",
        }
    }

    pub fn supports_live_preview(self) -> bool {
        matches!(
            self,
            PickerSource::Toc | PickerSource::Search { .. } | PickerSource::Annotations
        )
    }
}

#[derive(Debug, Clone)]
pub enum PickerPayload {
    Command {
        invocation: CommandInvocation,
        record_ex_mru: Option<String>,
    },
    Goto {
        page_idx: u32,
        norm_y: f32,
        record_ex_mru: Option<String>,
    },
    Buffer(BufferId),
    /// Pseudo-buffer: the per-pane library screen.
    Library,
    /// Pseudo-buffer: the empty/welcome screen.
    Welcome,
    RecentFile(PathBuf),
    Toc {
        page_idx: u32,
        norm_y: f32,
    },
    Bookmark(BookmarkEntry),
    SearchHit {
        page_idx: u32,
        norm_y: f32,
        hit_idx: usize,
    },
    Yank(String),
    TtsVoice(String),
    Highlight(crate::highlights::HighlightEntry),
    Dict(String),
    Workspace(String),
    Theme(String),
    Keymap(CommandInvocation),
    LibraryItem {
        key: String,
    },
}

#[derive(Debug, Clone)]
pub struct PickerCandidate {
    pub primary: String,
    pub marginalia: String,
    pub detail: Option<String>,
    pub is_frequent: bool,
    pub match_indices: Vec<u32>,
    pub payload: PickerPayload,
}

#[derive(Debug, Clone)]
pub struct RawCandidate {
    pub primary: String,
    pub marginalia: String,
    pub detail: Option<String>,
    pub mru_rank: Option<usize>,
    pub frecency_boost: i64,
    pub payload: PickerPayload,
}

impl PickerCandidate {
    fn new(primary: String, marginalia: String, payload: PickerPayload) -> Self {
        Self {
            primary,
            marginalia,
            detail: None,
            is_frequent: false,
            match_indices: Vec::new(),
            payload,
        }
    }

    fn from_raw(raw: &RawCandidate, match_indices: Vec<u32>) -> Self {
        Self {
            primary: raw.primary.clone(),
            marginalia: raw.marginalia.clone(),
            detail: raw.detail.clone(),
            is_frequent: raw.frecency_boost > 0,
            match_indices,
            payload: raw.payload.clone(),
        }
    }
}

impl RawCandidate {
    fn new(primary: String, marginalia: String, payload: PickerPayload) -> Self {
        Self {
            primary,
            marginalia,
            detail: None,
            mru_rank: None,
            frecency_boost: 0,
            payload,
        }
    }

    fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    fn with_mru_rank(mut self, mru_rank: Option<usize>) -> Self {
        self.mru_rank = mru_rank;
        self
    }

    fn with_frecency_boost(mut self, boost: i64) -> Self {
        self.frecency_boost = boost;
        self
    }
}

/// Time-decayed command frecency score (zoxide/Mozilla-style buckets).
pub fn command_frecency_score(count: u32, last_used_at: i64, now_unix: i64) -> f64 {
    let age_secs = now_unix.saturating_sub(last_used_at).max(0);
    let weight = if age_secs < 3_600 {
        4.0
    } else if age_secs < 86_400 {
        2.0
    } else if age_secs < 604_800 {
        1.0
    } else if age_secs < 2_592_000 {
        0.5
    } else {
        0.25
    };
    count as f64 * weight
}

/// Scores one raw candidate: primary-label hits far outweigh marginalia hits.
/// Returns the score and sorted, deduped primary match indices for highlighting.
fn score_raw_candidate(
    item: &RawCandidate,
    pattern: &Pattern,
    matcher: &mut Matcher,
    scratch: &mut Vec<char>,
) -> Option<(i64, Vec<u32>)> {
    let mut primary_indices = Vec::new();
    let primary_haystack = Utf32Str::new(&item.primary, scratch);
    let primary_score = pattern.indices(primary_haystack, matcher, &mut primary_indices);

    let marginalia_score = if primary_score.is_none() && !item.marginalia.is_empty() {
        let marginalia_haystack = Utf32Str::new(&item.marginalia, scratch);
        pattern.score(marginalia_haystack, matcher)
    } else {
        None
    };

    let total_score = match (primary_score, marginalia_score) {
        (Some(score), _) => (score as i64) * 10 + 10_000 + item.frecency_boost.min(500),
        (None, Some(score)) => score as i64 + item.frecency_boost.min(200),
        (None, None) => return None,
    };
    primary_indices.sort_unstable();
    primary_indices.dedup();
    Some((total_score, primary_indices))
}

#[derive(Debug, Clone)]
pub struct RecentFileEntry {
    pub path: PathBuf,
    pub title: String,
    pub page: u32,
    pub format: String,
}

pub struct PickerContext<'a> {
    pub commands: &'a CommandRegistry,
    pub config: &'a Config,
    pub active_buffer: Option<&'a Buffer>,
    pub mru_buffers: &'a [&'a Buffer],
    pub recent_files: &'a [RecentFileEntry],
    pub bookmarks: &'a [BookmarkEntry],
    pub mru_ex_commands: &'a [String],
    pub command_frecency: &'a HashMap<String, (u32, i64)>,
    pub now_unix_secs: i64,
    pub search_hits: &'a [SearchHit],
    pub yank_ring: &'a [String],
    pub highlights: &'a [crate::highlights::HighlightEntry],
    pub dicts: &'a [crate::dict::DictMetadata],
    pub workspaces: &'a std::collections::BTreeMap<String, crate::store::WorkspaceRecord>,
    pub library: Option<&'a crate::library::LibraryState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerEdit {
    Insert(String),
    Backspace,
    Delete,
    MoveLeft,
    MoveRight,
    Home,
    End,
    SetCursor(usize),
}

fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map_or(s.len(), |(idx, _)| idx)
}

pub struct PickerState {
    pub source: PickerSource,
    pub query: String,
    /// Char index of the insertion cursor in `query`; always `<= query.chars().count()`.
    pub query_cursor: usize,
    pub header_note: Option<String>,
    pub selected: usize,
    pub scroll_offset: usize,
    pub visible_rows: usize,
    pub candidates: Vec<PickerCandidate>,
    pub raw_items: Vec<RawCandidate>,
    pub pre_preview_state: Option<(Option<BufferId>, ScrollAnchor, u32)>,
    pub preview_moved: bool,
    matcher: Matcher,
}

impl PickerState {
    pub fn open(
        source: PickerSource,
        ctx: &PickerContext<'_>,
        origin_state: (Option<BufferId>, ScrollAnchor, u32),
    ) -> Self {
        let visible_rows = crate::config::constants::PICKER_VISIBLE_ROWS;
        let raw_items = if source.is_search() {
            Vec::new()
        } else {
            build_raw_candidates(source, ctx)
        };
        let raw_count = raw_items.len();
        let mut state = Self {
            source,
            query: String::new(),
            query_cursor: 0,
            header_note: None,
            selected: 0,
            scroll_offset: 0,
            visible_rows,
            candidates: Vec::new(),
            raw_items,
            pre_preview_state: Some(origin_state),
            preview_moved: false,
            matcher: Matcher::new(MatcherConfig::DEFAULT),
        };
        state.refilter(ctx);
        tracing::debug!(
            source = ?source,
            raw_count,
            candidate_count = state.candidates.len(),
            "opened picker"
        );
        state
    }

    pub fn set_query(&mut self, query: String, ctx: &PickerContext<'_>) {
        self.query_cursor = query.chars().count();
        self.query = query;
        self.selected = 0;
        self.scroll_offset = 0;
        self.refilter(ctx);
    }

    /// Cursor-aware edit of `query` that keeps the cursor placed; returns whether it changed.
    pub fn apply_edit(
        &mut self,
        edit: PickerEdit,
        refilter: bool,
        ctx: &PickerContext<'_>,
    ) -> bool {
        let len = self.query.chars().count();
        let cur = self.query_cursor.min(len);
        let changed = match edit {
            PickerEdit::Insert(text) => {
                if text.is_empty() {
                    false
                } else {
                    let byte = char_to_byte(&self.query, cur);
                    self.query.insert_str(byte, &text);
                    self.query_cursor = cur + text.chars().count();
                    true
                }
            }
            PickerEdit::Backspace => {
                if cur == 0 {
                    false
                } else {
                    let start = char_to_byte(&self.query, cur - 1);
                    let end = char_to_byte(&self.query, cur);
                    self.query.replace_range(start..end, "");
                    self.query_cursor = cur - 1;
                    true
                }
            }
            PickerEdit::Delete => {
                if cur >= len {
                    false
                } else {
                    let start = char_to_byte(&self.query, cur);
                    let end = char_to_byte(&self.query, cur + 1);
                    self.query.replace_range(start..end, "");
                    self.query_cursor = cur;
                    true
                }
            }
            PickerEdit::MoveLeft => {
                self.query_cursor = cur.saturating_sub(1);
                false
            }
            PickerEdit::MoveRight => {
                self.query_cursor = (cur + 1).min(len);
                false
            }
            PickerEdit::Home => {
                self.query_cursor = 0;
                false
            }
            PickerEdit::End => {
                self.query_cursor = len;
                false
            }
            PickerEdit::SetCursor(col) => {
                self.query_cursor = col.min(len);
                false
            }
        };
        if changed && refilter {
            self.selected = 0;
            self.scroll_offset = 0;
            self.refilter(ctx);
        }
        changed
    }

    pub fn refresh_search_results(&mut self, hits: &[SearchHit], header_note: Option<String>) {
        if !self.source.is_search() {
            tracing::trace!(
                source = ?self.source,
                "ignoring search results for non-search picker"
            );
            return;
        }
        self.header_note = header_note;
        self.raw_items.clear();
        self.candidates = build_search_picker_candidates(hits);
        if self.candidates.is_empty() {
            self.selected = 0;
            self.scroll_offset = 0;
        } else {
            self.selected = self.selected.min(self.candidates.len() - 1);
            let visible = self.visible_rows.max(1);
            self.scroll_offset = self
                .scroll_offset
                .min(self.candidates.len().saturating_sub(visible));
            self.ensure_selected_visible();
        }
        tracing::trace!(
            hit_count = hits.len(),
            candidate_count = self.candidates.len(),
            selected = self.selected,
            "refreshed search picker results"
        );
    }

    /// Slide the scroll window just enough to keep `selected` visible.
    fn ensure_selected_visible(&mut self) {
        let visible = self.visible_rows.max(1);
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + visible {
            self.scroll_offset = self.selected + 1 - visible;
        }
    }

    pub fn clear_query(&mut self, ctx: &PickerContext<'_>) {
        self.set_query(String::new(), ctx);
    }

    pub fn delete_word_backwards(&mut self, ctx: &PickerContext<'_>) {
        let (next, next_cursor) = delete_word_before_cursor(&self.query, self.query_cursor);
        self.query = next;
        self.query_cursor = next_cursor;
        self.selected = 0;
        self.scroll_offset = 0;
        self.refilter(ctx);
    }

    pub fn move_selection(&mut self, delta: isize) -> bool {
        if self.candidates.is_empty() {
            self.selected = 0;
            self.scroll_offset = 0;
            return false;
        }
        let len = self.candidates.len() as isize;
        let next = (self.selected as isize + delta).rem_euclid(len) as usize;
        if next == self.selected {
            return false;
        }
        self.selected = next;
        self.ensure_selected_visible();
        true
    }

    pub fn visible_slice(&self) -> (usize, &[PickerCandidate]) {
        if self.candidates.is_empty() {
            return (0, &[]);
        }
        let visible = self.visible_rows.max(1);
        // Clamp to `len - ROWS`, not `len - 1`, so a shrunk list has no one-row tail.
        let start = self
            .scroll_offset
            .min(self.candidates.len().saturating_sub(visible));
        let end = (start + visible).min(self.candidates.len());
        (start, &self.candidates[start..end])
    }

    pub fn selected_candidate(&self) -> Option<&PickerCandidate> {
        self.candidates.get(self.selected)
    }

    pub fn refilter(&mut self, ctx: &PickerContext<'_>) {
        if matches!(self.source, PickerSource::Commands { ex: true }) {
            self.filter_ex(ctx);
            return;
        }
        if self.source.is_search() {
            self.candidates = build_search_picker_candidates(ctx.search_hits);
            tracing::trace!(
                source = ?self.source,
                candidate_count = self.candidates.len(),
                "refiltered search picker"
            );
            return;
        }

        let query = self.query.trim();
        if query.is_empty() {
            self.candidates = self
                .raw_items
                .iter()
                .map(|raw| PickerCandidate::from_raw(raw, Vec::new()))
                .collect();
            tracing::trace!(
                source = ?self.source,
                has_query = false,
                candidate_count = self.candidates.len(),
                "refiltered picker"
            );
            return;
        }

        if self.source == PickerSource::Library
            && let Some(lib) = ctx.library
        {
            let filter = crate::library::ParsedLibraryFilter::parse(query);
            let terms: Vec<String> = filter
                .free_text
                .split_whitespace()
                .map(str::to_lowercase)
                .collect();
            self.candidates = self
                .raw_items
                .iter()
                .filter(|raw| {
                    let PickerPayload::LibraryItem { key } = &raw.payload else {
                        return false;
                    };
                    let Some(&idx) = lib.key_to_idx.get(key) else {
                        return false;
                    };
                    let item = &lib.all_items[idx];
                    if !filter.matches_structured(item) {
                        return false;
                    }
                    if !terms.is_empty() {
                        let hay = item.search_haystack.to_lowercase();
                        if !terms.iter().all(|t| hay.contains(t.as_str())) {
                            return false;
                        }
                    }
                    true
                })
                .map(|raw| PickerCandidate::from_raw(raw, Vec::new()))
                .collect();
            tracing::trace!(
                source = ?self.source,
                has_query = true,
                query_len = query.len(),
                candidate_count = self.candidates.len(),
                "refiltered library picker"
            );
            return;
        }

        let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
        let mut scratch = Vec::new();
        let mut scored: Vec<(i64, PickerCandidate)> = Vec::new();

        for item in &self.raw_items {
            let Some((total_score, primary_indices)) =
                score_raw_candidate(item, &pattern, &mut self.matcher, &mut scratch)
            else {
                continue;
            };
            scored.push((
                total_score,
                PickerCandidate::from_raw(item, primary_indices),
            ));
        }

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.primary.cmp(&b.1.primary)));
        self.candidates = scored.into_iter().map(|(_, c)| c).collect();
        tracing::trace!(
            source = ?self.source,
            has_query = true,
            query_len = query.len(),
            raw_count = self.raw_items.len(),
            candidate_count = self.candidates.len(),
            "refiltered picker"
        );
    }
}

/// Drop the last word (`C-w`), keeping one trailing whitespace char.
pub fn delete_last_word(query: &str) -> String {
    let trimmed = query.trim_end_matches(char::is_whitespace);
    match trimmed
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
    {
        Some((idx, ch)) => trimmed[..idx + ch.len_utf8()].to_owned(),
        None => String::new(),
    }
}

/// Drops the word before `cursor_char` (`C-w`), returning the new query and cursor.
pub fn delete_word_before_cursor(query: &str, cursor_char: usize) -> (String, usize) {
    let len = query.chars().count();
    let byte = char_to_byte(query, cursor_char.min(len));
    let (before, after) = query.split_at(byte);
    let new_before = delete_last_word(before);
    let new_cursor = new_before.chars().count();
    (format!("{new_before}{after}"), new_cursor)
}

/// Builds the unfiltered candidates a picker source offers before query scoring.
fn build_raw_candidates(source: PickerSource, ctx: &PickerContext<'_>) -> Vec<RawCandidate> {
    match source {
        PickerSource::Commands { .. } => {
            // First keybinding chord per command for marginalia; `normal` wins over `global`.
            let mut key_by_cmd: HashMap<&str, String> = HashMap::new();
            for (seq, binding_value) in ctx
                .config
                .raw
                .keymap
                .normal
                .iter()
                .chain(ctx.config.raw.keymap.global.iter())
            {
                let cmd_name = match binding_value {
                    crate::config::BindingValue::Command(c) => Some(c.as_str()),
                    crate::config::BindingValue::Detailed {
                        cmd: Some(c),
                        unbind: false,
                        ..
                    } => Some(c.as_str()),
                    _ => None,
                };
                if let Some(name) = cmd_name {
                    key_by_cmd.entry(name).or_insert_with(|| seq.clone());
                }
            }

            // MRU entries may carry args or be bare goto tokens; rank by first
            // token so they resurface on empty `:`, keeping the earliest rank.
            let mut mru_map: HashMap<&str, usize> = HashMap::new();
            for (i, s) in ctx.mru_ex_commands.iter().enumerate() {
                if let Some(token) = s.split_whitespace().next() {
                    mru_map.entry(token).or_insert(i);
                }
            }

            let mut items: Vec<RawCandidate> = ctx
                .commands
                .all()
                .map(|spec| {
                    let alias_str = if spec.aliases.is_empty() {
                        String::new()
                    } else {
                        format!(":{}", spec.aliases.join(" :"))
                    };
                    let key_str = key_by_cmd.get(spec.name).cloned().unwrap_or_default();
                    let marginalia = match (key_str.is_empty(), alias_str.is_empty()) {
                        (false, false) => format!("{alias_str}  {key_str}"),
                        (false, true) => key_str,
                        (true, false) => alias_str,
                        (true, true) => spec.description.to_owned(),
                    };
                    let mru_rank = mru_map.get(spec.name).copied().or_else(|| {
                        spec.aliases
                            .iter()
                            .filter_map(|a| mru_map.get(a).copied())
                            .min()
                    });
                    let frec = std::iter::once(spec.name)
                        .chain(spec.aliases.iter().copied())
                        .filter_map(|k| ctx.command_frecency.get(k))
                        .map(|&(count, ts)| command_frecency_score(count, ts, ctx.now_unix_secs))
                        .fold(0.0_f64, f64::max);
                    let frecency_boost = (frec * 20.0).round() as i64;
                    RawCandidate::new(
                        spec.name.to_owned(),
                        marginalia,
                        PickerPayload::Command {
                            invocation: CommandInvocation::new(spec.name),
                            record_ex_mru: Some(spec.name.to_owned()),
                        },
                    )
                    .with_detail(spec.description)
                    .with_mru_rank(mru_rank)
                    .with_frecency_boost(frecency_boost)
                })
                .collect();
            // Most useful first: frecency, then MRU recency, then name.
            items.sort_by(|a, b| {
                b.frecency_boost
                    .cmp(&a.frecency_boost)
                    .then_with(|| match (a.mru_rank, b.mru_rank) {
                        (Some(x), Some(y)) => x.cmp(&y),
                        (Some(_), None) => std::cmp::Ordering::Less,
                        (None, Some(_)) => std::cmp::Ordering::Greater,
                        (None, None) => std::cmp::Ordering::Equal,
                    })
                    .then_with(|| a.primary.cmp(&b.primary))
            });
            items
        }
        PickerSource::Buffers => {
            // MRU order with the alternate buffer first: index 0 must never be
            // the active pane's current buffer.
            let mut ordered: Vec<&Buffer> = ctx.mru_buffers.to_vec();
            if let Some(active) = ctx.active_buffer
                && ordered.len() >= 2
                && ordered[0].id == active.id
            {
                ordered.swap(0, 1);
            }
            let open_paths: std::collections::HashSet<&std::path::Path> =
                ordered.iter().map(|b| b.path.as_path()).collect();
            let mut out: Vec<RawCandidate> = ordered
                .into_iter()
                .map(|buffer| {
                    let display_path = crate::config::xdg::shorten_home(&buffer.path);
                    RawCandidate::new(
                        buffer.title.clone(),
                        format!("{}  {}", buffer.format.as_str(), display_path),
                        PickerPayload::Buffer(buffer.id),
                    )
                    .with_detail(display_path)
                })
                .collect();
            // Recent files not already open follow the buffers so `SPC ,`
            // switches across both.
            for recent in ctx.recent_files {
                if open_paths.contains(recent.path.as_path()) {
                    continue;
                }
                let display_path = crate::config::xdg::shorten_home(&recent.path);
                out.push(
                    RawCandidate::new(
                        recent.title.clone(),
                        format!(
                            "recent {} p.{}  {}",
                            recent.format,
                            recent.page + 1,
                            display_path
                        ),
                        PickerPayload::RecentFile(recent.path.clone()),
                    )
                    .with_detail(display_path),
                );
            }
            // Pseudo-buffers at the tail so switching to them never disturbs MRU ordering.
            out.push(RawCandidate::new(
                "Library".to_owned(),
                "leaf  library".to_owned(),
                PickerPayload::Library,
            ));
            out.push(RawCandidate::new(
                "Welcome".to_owned(),
                "leaf  welcome screen".to_owned(),
                PickerPayload::Welcome,
            ));
            out
        }
        PickerSource::Toc => {
            let Some(buffer) = ctx.active_buffer else {
                return Vec::new();
            };
            buffer
                .toc
                .iter()
                .map(|entry| {
                    let indent = "  ".repeat(entry.depth.min(6));
                    RawCandidate::new(
                        format!("{indent}{}", sanitize_single_line(&entry.title)),
                        format!("p.{}", entry.page_idx + 1),
                        PickerPayload::Toc {
                            page_idx: entry.page_idx,
                            norm_y: entry.norm_y,
                        },
                    )
                })
                .collect()
        }
        PickerSource::Annotations => {
            let mut out: Vec<RawCandidate> = ctx
                .bookmarks
                .iter()
                .map(|bookmark| {
                    let kind = if bookmark.is_local() {
                        "local"
                    } else {
                        "global"
                    };
                    let primary = if bookmark.is_local() {
                        format!("[{}] {}", bookmark.register, bookmark.label)
                    } else {
                        format!(
                            "[{}] {} — {}",
                            bookmark.register, bookmark.title, bookmark.label
                        )
                    };
                    RawCandidate::new(
                        sanitize_single_line(&primary),
                        format!("mark · {kind} · p.{}", bookmark.page + 1),
                        PickerPayload::Bookmark(bookmark.clone()),
                    )
                })
                .collect();
            for h in ctx
                .highlights
                .iter()
                .filter(|h| ctx.active_buffer.is_none_or(|b| b.path == h.doc_path))
            {
                out.push(highlight_candidate(h, true));
            }
            out
        }
        PickerSource::Search { .. } => Vec::new(),
        PickerSource::Yanks => ctx
            .yank_ring
            .iter()
            .map(|text| {
                RawCandidate::new(
                    sanitize_single_line(text),
                    format!("{} chars", text.chars().count()),
                    PickerPayload::Yank(text.clone()),
                )
            })
            .collect(),
        PickerSource::TtsVoices => preset_candidates(
            crate::tts::BUILTIN_VOICES,
            &ctx.config.raw.tts.voice,
            PickerPayload::TtsVoice,
        ),
        PickerSource::Dicts => ctx
            .dicts
            .iter()
            .map(|d| {
                let state = if d.enabled { "ON" } else { "OFF" };
                RawCandidate::new(
                    d.title.clone(),
                    format!("[{state}] prio {} · {} entries", d.priority, d.entry_count),
                    PickerPayload::Dict(d.title.clone()),
                )
            })
            .collect(),
        PickerSource::Workspaces => ctx
            .workspaces
            .values()
            .map(|ws| {
                let layout = if ws.dual { "dual" } else { "single" };
                let primary = ws
                    .primary_path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "empty".to_owned());
                RawCandidate::new(
                    ws.name.clone(),
                    format!("{layout} · {primary} p.{}", ws.primary_page + 1),
                    PickerPayload::Workspace(ws.name.clone()),
                )
            })
            .collect(),
        PickerSource::Themes => preset_candidates(
            crate::config::theme::BUILTIN_THEME_NAMES,
            &ctx.config.raw.theme.name,
            PickerPayload::Theme,
        ),
        PickerSource::Keymaps => keymap_candidates(ctx),
        PickerSource::Library => library_candidates(ctx),
        PickerSource::Password => Vec::new(),
    }
}

fn highlight_candidate(
    h: &crate::highlights::HighlightEntry,
    with_kind_prefix: bool,
) -> RawCandidate {
    let primary = if h.note.trim().is_empty() {
        sanitize_single_line(&h.text)
    } else {
        format!(
            "{} — {}",
            sanitize_single_line(&h.note),
            sanitize_single_line(&h.text)
        )
    };
    let meta = if with_kind_prefix {
        format!("hl · {} · p.{}", h.color.label(), h.page + 1)
    } else {
        format!("{} · p.{}", h.color.label(), h.page + 1)
    };
    RawCandidate::new(primary, meta, PickerPayload::Highlight(h.clone()))
}

fn keymap_candidates(ctx: &PickerContext<'_>) -> Vec<RawCandidate> {
    let km = &ctx.config.raw.keymap;
    let modes: &[(
        &str,
        &std::collections::BTreeMap<String, crate::config::BindingValue>,
    )] = &[
        ("global", &km.global),
        ("normal", &km.normal),
        ("welcome", &km.welcome),
        ("library", &km.library),
        ("magnify", &km.magnify),
        ("page_map", &km.page_map),
        ("picker", &km.picker),
    ];
    let mut out = Vec::new();
    for (mode, map) in modes {
        for (chord, val) in *map {
            let (cmd, custom_desc, args) = match val {
                crate::config::BindingValue::Command(c) => (c.as_str(), None, Vec::new()),
                crate::config::BindingValue::Chain(_) => continue,
                crate::config::BindingValue::Detailed {
                    cmd: Some(c),
                    args,
                    desc,
                    unbind,
                } if !unbind => (c.as_str(), desc.as_deref(), args.clone()),
                crate::config::BindingValue::Detailed { .. } => continue,
            };
            let inv = CommandInvocation::new(cmd).with_args(args);
            let desc = custom_desc
                .filter(|d| !d.trim().is_empty())
                .or_else(|| {
                    ctx.commands
                        .all()
                        .find(|s| s.name == cmd)
                        .map(|s| s.description)
                })
                .unwrap_or("");
            let primary = format!("{chord}  {cmd}");
            let marginalia = if desc.is_empty() {
                format!("[{mode}]")
            } else {
                format!("[{mode}] {desc}")
            };
            let mut cand = RawCandidate::new(primary, marginalia, PickerPayload::Keymap(inv));
            if !desc.is_empty() {
                cand = cand.with_detail(desc);
            }
            out.push(cand);
        }
    }
    out
}

fn library_candidates(ctx: &PickerContext<'_>) -> Vec<RawCandidate> {
    let Some(lib) = ctx.library else {
        return Vec::new();
    };
    let fmt_prio = &ctx.config.raw.calibre.format_priority;
    let mut out = Vec::with_capacity(lib.all_items.len());
    for section in &lib.all_sections {
        for &idx in &section.items {
            let item = &lib.all_items[idx];
            let vol = item.list_volume_column(section.kind);
            let fmt_prog = item.list_format_progress(fmt_prio);
            let meta = if vol.is_empty() {
                fmt_prog
            } else {
                format!("{vol} · {fmt_prog}")
            };
            let detail = {
                let auth = item.authors_display();
                if auth.is_empty() {
                    section.name.clone()
                } else {
                    format!("{} — {}", section.name, auth)
                }
            };
            out.push(
                RawCandidate::new(
                    item.title().to_owned(),
                    meta,
                    PickerPayload::LibraryItem {
                        key: item.key.clone(),
                    },
                )
                .with_detail(detail),
            );
        }
    }
    out
}

fn preset_candidates(
    items: &[&str],
    active: &str,
    make_payload: impl Fn(String) -> PickerPayload,
) -> Vec<RawCandidate> {
    items
        .iter()
        .map(|&name| {
            let note = if active == name { "active" } else { "preset" };
            RawCandidate::new(
                name.to_owned(),
                note.to_owned(),
                make_payload(name.to_owned()),
            )
        })
        .collect()
}

fn sanitize_single_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn build_search_picker_candidates(hits: &[SearchHit]) -> Vec<PickerCandidate> {
    hits.iter()
        .map(|hit| {
            PickerCandidate::new(
                sanitize_single_line(&hit.snippet),
                format!("p.{}", hit.page_idx + 1),
                PickerPayload::SearchHit {
                    page_idx: hit.page_idx,
                    norm_y: hit.norm_y,
                    hit_idx: hit.hit_idx,
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{PickerEdit, delete_last_word, delete_word_before_cursor};

    #[test]
    fn delete_last_word_slices_at_char_boundaries() {
        assert_eq!(delete_last_word("foo bar"), "foo ");
        assert_eq!(delete_last_word("foo bar "), "foo ");
        assert_eq!(delete_last_word("foobar"), "");
        assert_eq!(delete_last_word(""), "");
        assert_eq!(delete_last_word("   "), "");
        // Multibyte whitespace must slice on char boundaries.
        assert_eq!(delete_last_word("foo\u{00A0}bar"), "foo\u{00A0}");
        assert_eq!(delete_last_word("foo\u{2003}bar"), "foo\u{2003}");
        assert_eq!(delete_last_word("foo\u{2003}bar\u{00A0}"), "foo\u{2003}");
    }

    #[test]
    fn delete_word_before_cursor_preserves_suffix_and_cursor() {
        // Cursor after "beta" in "alpha beta gamma" (char 10).
        let (next, cursor) = delete_word_before_cursor("alpha beta gamma", 10);
        assert_eq!(next, "alpha  gamma");
        assert_eq!(cursor, 6);

        // Cursor at 0 is a no-op.
        let (next, cursor) = delete_word_before_cursor("alpha beta", 0);
        assert_eq!(next, "alpha beta");
        assert_eq!(cursor, 0);

        // Cursor at end matches delete_last_word.
        let (next, cursor) = delete_word_before_cursor("alpha beta", 10);
        assert_eq!(next, "alpha ");
        assert_eq!(cursor, 6);

        // Multibyte chars: cursor after "βγ" (char 4).
        let (next, cursor) = delete_word_before_cursor("α\u{00A0}βγ δ", 4);
        assert_eq!(next, "α\u{00A0} δ");
        assert_eq!(cursor, 2);
    }

    #[test]
    fn picker_edit_keeps_cursor_consistent_with_multibyte_text() {
        let mut s = "αβγ".to_owned();
        let cur = 1;
        let byte = super::char_to_byte(&s, cur);
        s.insert(byte, 'x');
        assert_eq!(s, "αxβγ");
        assert_eq!(PickerEdit::MoveLeft, PickerEdit::MoveLeft);
    }

    #[test]
    fn command_frecency_decays_by_age_and_rewards_frequency() {
        let now = 1_700_000_000;
        let recent_single = super::command_frecency_score(1, now - 60, now);
        let old_single = super::command_frecency_score(1, now - 10 * 86_400, now);
        let frequent_old = super::command_frecency_score(20, now - 10 * 86_400, now);
        assert!(recent_single > old_single);
        assert!(frequent_old > recent_single);
    }
}
