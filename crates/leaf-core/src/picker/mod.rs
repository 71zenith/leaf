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
    Commands,
    ExCommand,
    Buffers,
    RecentFiles,
    Toc,
    Bookmarks,
    Search,
    SearchBackward,
    Yanks,
}

impl PickerSource {
    pub fn is_search(self) -> bool {
        matches!(self, PickerSource::Search | PickerSource::SearchBackward)
    }

    pub fn title(self) -> &'static str {
        match self {
            PickerSource::Commands => "Commands",
            PickerSource::ExCommand => "Ex Command",
            PickerSource::Buffers => "Buffers",
            PickerSource::RecentFiles => "Recent Files",
            PickerSource::Toc => "Table of Contents",
            PickerSource::Bookmarks => "Bookmarks",
            PickerSource::Search => "Search",
            PickerSource::SearchBackward => "Search Backward",
            PickerSource::Yanks => "Yank Ring",
        }
    }

    /// Placeholder hint for the query input, named for what this
    /// picker actually matches (not one generic "type to filter").
    pub fn query_placeholder(self) -> &'static str {
        match self {
            PickerSource::Commands => "command name",
            PickerSource::ExCommand => "ex command",
            PickerSource::Buffers => "buffer name",
            PickerSource::RecentFiles => "recent file",
            PickerSource::Toc => "chapter title",
            PickerSource::Bookmarks => "bookmark label",
            PickerSource::Search | PickerSource::SearchBackward => "text to find",
            PickerSource::Yanks => "yanked text",
        }
    }

    /// Empty-list message for this picker: when nothing was filtered
    /// (empty query) it names the missing thing; when a query
    /// filtered everything out it says so.
    pub fn empty_text(self, has_query: bool) -> &'static str {
        match self {
            PickerSource::Commands | PickerSource::ExCommand => {
                if has_query {
                    "No matching commands"
                } else {
                    "No commands"
                }
            }
            PickerSource::Buffers => {
                if has_query {
                    "No matching buffers"
                } else {
                    "No buffers"
                }
            }
            PickerSource::RecentFiles => {
                if has_query {
                    "No matching recent files"
                } else {
                    "No recent files"
                }
            }
            PickerSource::Toc => {
                if has_query {
                    "No matching chapters"
                } else {
                    "No chapters in this document"
                }
            }
            PickerSource::Bookmarks => {
                if has_query {
                    "No matching bookmarks"
                } else {
                    "No bookmarks set"
                }
            }
            PickerSource::Search | PickerSource::SearchBackward => "No matches",
            PickerSource::Yanks => {
                if has_query {
                    "No matching yanks"
                } else {
                    "Yank ring is empty"
                }
            }
        }
    }

    pub fn prompt_prefix(self) -> &'static str {
        match self {
            PickerSource::ExCommand => ":",
            PickerSource::Search => "/",
            PickerSource::SearchBackward => "?",
            _ => "> ",
        }
    }

    pub fn supports_live_preview(self) -> bool {
        matches!(
            self,
            PickerSource::Toc
                | PickerSource::Search
                | PickerSource::SearchBackward
                | PickerSource::Bookmarks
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
}

#[derive(Debug, Clone)]
pub struct PickerCandidate {
    pub primary: String,
    pub marginalia: String,
    pub match_indices: Vec<u32>,
    pub payload: PickerPayload,
}

#[derive(Debug, Clone)]
pub struct RawCandidate {
    pub primary: String,
    pub marginalia: String,
    pub mru_rank: Option<usize>,
    pub payload: PickerPayload,
}

impl PickerCandidate {
    fn new(primary: String, marginalia: String, payload: PickerPayload) -> Self {
        Self {
            primary,
            marginalia,
            match_indices: Vec::new(),
            payload,
        }
    }

    fn from_raw(raw: &RawCandidate, match_indices: Vec<u32>) -> Self {
        Self {
            primary: raw.primary.clone(),
            marginalia: raw.marginalia.clone(),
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
            mru_rank: None,
            payload,
        }
    }

    fn with_mru_rank(mut self, mru_rank: Option<usize>) -> Self {
        self.mru_rank = mru_rank;
        self
    }
}

/// Fuzzy-score one raw candidate against `pattern`: primary-label
/// hits weigh far above marginalia hits. Returns the score plus the
/// sorted/deduped primary match indices for highlighting.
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
        (Some(score), _) => (score as i64) * 10 + 10_000,
        (None, Some(score)) => score as i64,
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
    pub search_hits: &'a [SearchHit],
    pub yank_ring: &'a [String],
}

pub struct PickerState {
    pub source: PickerSource,
    pub query: String,
    /// Bumped on every programmatic query change (clear-line,
    /// delete-word, harness injection). The UI keys its TextInput
    /// id by this generation so externally-set queries actually
    /// re-sync the displayed text (iced otherwise never re-runs
    /// TextInput's layout value-sync for external changes).
    pub query_generation: u64,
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
        let visible_rows = ctx.config.raw.picker.visible_rows;
        let raw_items = if source.is_search() {
            Vec::new()
        } else {
            build_raw_candidates(source, ctx)
        };
        let mut state = Self {
            source,
            query: String::new(),
            query_generation: 0,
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
        state
    }

    pub fn set_query(&mut self, query: String, ctx: &PickerContext<'_>) {
        self.query = query;
        self.selected = 0;
        self.scroll_offset = 0;
        self.refilter(ctx);
    }

    pub fn refresh_search_results(&mut self, hits: &[SearchHit], header_note: Option<String>) {
        if !self.source.is_search() {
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
        let next = delete_last_word(&self.query);
        self.set_query(next, ctx);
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
        // Backfill the window after shrink: clamp to `len - ROWS`, not
        // `len - 1`, so the tail does not render as a single row .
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
        if self.source == PickerSource::ExCommand {
            self.filter_ex(ctx);
            return;
        }
        if self.source.is_search() {
            self.candidates = build_search_picker_candidates(ctx.search_hits);
            return;
        }

        let query = self.query.trim();
        if query.is_empty() {
            self.candidates = self
                .raw_items
                .iter()
                .map(|raw| PickerCandidate::from_raw(raw, Vec::new()))
                .collect();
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
    }

    fn filter_ex(&mut self, ctx: &PickerContext<'_>) {
        let query_raw = self.query.trim();
        let mut results: Vec<PickerCandidate> = Vec::new();

        // Check for implicit `:46` or logical label jump at the top.
        if !query_raw.is_empty()
            && !query_raw.chars().any(char::is_whitespace)
            && let Some(goto_cand) = resolve_ex_page_jump(query_raw, ctx.active_buffer)
        {
            results.push(goto_cand);
        }

        if query_raw.is_empty() {
            // Empty `:` sorts MRU Ex commands to the top. Synthesize entries
            // for recorded MRU strings carrying args/goto tokens ,
            // which plain spec candidates cannot represent.
            let mut synthesized: Vec<PickerCandidate> = Vec::new();
            let mut synthesized_cmds: Vec<String> = Vec::new();
            for recorded in ctx.mru_ex_commands {
                let trimmed = recorded.trim();
                let Some(token) = trimmed.split_whitespace().next() else {
                    continue;
                };
                // Bare goto tokens (`46`, logical labels) have no spec candidate.
                if trimmed.split_whitespace().count() == 1
                    && let Some(goto) = resolve_ex_page_jump(token, ctx.active_buffer)
                {
                    synthesized.push(goto);
                    continue;
                }
                let Some(item) = self.raw_items.iter().find(|item| {
                    item.primary == token
                        || item
                            .marginalia
                            .split_whitespace()
                            .any(|tok| tok.strip_prefix(':') == Some(token))
                }) else {
                    continue;
                };
                let args_tail = trimmed[token.len()..].trim();
                let mut payload = item.payload.clone();
                let mut primary = item.primary.clone();
                if !args_tail.is_empty()
                    && let PickerPayload::Command {
                        invocation,
                        record_ex_mru,
                    } = &mut payload
                {
                    invocation.args = args_tail.split_whitespace().map(str::to_owned).collect();
                    *record_ex_mru = Some(recorded.clone());
                    primary = format!("{} {}", invocation.name, args_tail);
                }
                if let PickerPayload::Command { invocation, .. } = &payload {
                    synthesized_cmds.push(invocation.name.clone());
                }
                synthesized.push(PickerCandidate::new(
                    primary,
                    item.marginalia.clone(),
                    payload,
                ));
            }

            // Empty `:` sorts MRU Ex commands to the top.
            let mut ordered = self.raw_items.clone();
            ordered.sort_by_key(|item| item.mru_rank.unwrap_or(usize::MAX));
            results.extend(synthesized);
            results.extend(
                ordered
                    .into_iter()
                    .filter(|r| match &r.payload {
                        PickerPayload::Command { invocation, .. } => {
                            !synthesized_cmds.contains(&invocation.name)
                        }
                        _ => true,
                    })
                    .map(|raw| PickerCandidate::new(raw.primary, raw.marginalia, raw.payload)),
            );
            self.candidates = results;
            return;
        }

        let (cmd_token, args_tail) = match query_raw.split_once(char::is_whitespace) {
            Some((head, tail)) => (head, tail.trim()),
            None => (query_raw, ""),
        };

        let pattern = Pattern::parse(cmd_token, CaseMatching::Smart, Normalization::Smart);
        let mut scratch = Vec::new();
        let mut scored: Vec<(i64, PickerCandidate)> = Vec::new();

        for item in &self.raw_items {
            let Some((mut score, indices)) =
                score_raw_candidate(item, &pattern, &mut self.matcher, &mut scratch)
            else {
                continue;
            };

            let alias_exact = item
                .marginalia
                .split_whitespace()
                .any(|token| token.strip_prefix(':') == Some(cmd_token));
            if item.primary == cmd_token {
                score += 50_000;
            } else if alias_exact {
                score += 45_000;
            }
            if let Some(mru) = item.mru_rank {
                score += (500i64 - mru as i64).max(0);
            }

            // Only the exact command receives the args tail; fuzzy
            // matches keep their own args/labels so Enter on a non-exact row
            // cannot execute it with another command's args.
            let is_exact = item.primary == cmd_token || alias_exact;
            let mut payload = item.payload.clone();
            let mut primary = item.primary.clone();
            if is_exact && !args_tail.is_empty() {
                let args: Vec<String> = args_tail.split_whitespace().map(str::to_owned).collect();
                if let PickerPayload::Command {
                    invocation,
                    record_ex_mru,
                } = &mut payload
                {
                    invocation.args = args;
                    *record_ex_mru = Some(query_raw.to_owned());
                    primary = format!("{} {}", invocation.name, args_tail);
                }
            }

            scored.push((
                score,
                PickerCandidate {
                    primary,
                    marginalia: item.marginalia.clone(),
                    match_indices: indices,
                    payload,
                },
            ));
        }

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.primary.cmp(&b.1.primary)));
        results.extend(scored.into_iter().map(|(_, c)| c));
        self.candidates = results;
    }
}

/// Drop the last word (`C-w`), keeping one trailing whitespace char.
///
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

/// Match PDF logical labels first (`:46`, `:ix`), falling back to 1-based physical page.
fn resolve_ex_page_jump(token: &str, buffer: Option<&Buffer>) -> Option<PickerCandidate> {
    let buffer = buffer?;
    let total = buffer.page_count();
    if total == 0 {
        return None;
    }

    // 1. Check logical page labels first (case-insensitive exact match).
    for (idx, label_opt) in buffer.page_labels.iter().enumerate() {
        if let Some(label) = label_opt
            && label.eq_ignore_ascii_case(token)
        {
            let physical_page = idx + 1;
            return Some(PickerCandidate::new(
                format!("Jump to p.{label} (physical {physical_page})"),
                format!("{physical_page}/{total}"),
                PickerPayload::Goto {
                    page_idx: idx as u32,
                    norm_y: 0.0,
                    record_ex_mru: Some(token.to_owned()),
                },
            ));
        }
    }

    // 2. Fallback to bare 1-based physical page integer.
    if let Ok(page) = token.parse::<usize>()
        && page >= 1
        && page <= total
    {
        return Some(PickerCandidate::new(
            format!("Jump to p.{page}"),
            format!("{page}/{total}"),
            PickerPayload::Goto {
                page_idx: (page - 1) as u32,
                norm_y: 0.0,
                record_ex_mru: Some(token.to_owned()),
            },
        ));
    }

    None
}

fn build_raw_candidates(source: PickerSource, ctx: &PickerContext<'_>) -> Vec<RawCandidate> {
    match source {
        PickerSource::Commands | PickerSource::ExCommand => {
            // Map command name -> first keybinding chord for Marginalia display.
            let mut key_by_cmd: HashMap<&str, String> = HashMap::new();
            for (seq, binding_value) in &ctx.config.raw.keymap.normal {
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

            // Recorded MRU entries may carry args (`set spread dual`) or be a
            // bare goto token (`46`); rank by first token so they resurface
            // on empty `:` . Keep the earliest rank per token.
            let mut mru_map: HashMap<&str, usize> = HashMap::new();
            for (i, s) in ctx.mru_ex_commands.iter().enumerate() {
                if let Some(token) = s.split_whitespace().next() {
                    mru_map.entry(token).or_insert(i);
                }
            }

            ctx.commands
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
                    RawCandidate::new(
                        spec.name.to_owned(),
                        marginalia,
                        PickerPayload::Command {
                            invocation: CommandInvocation::new(spec.name),
                            record_ex_mru: Some(spec.name.to_owned()),
                        },
                    )
                    .with_mru_rank(mru_rank)
                })
                .collect()
        }
        PickerSource::Buffers => {
            // MRU-sorted with the alternate buffer pre-selected at index 0.
            // Index 0 must never be the active pane's current buffer (Enter
            let mut ordered: Vec<&Buffer> = ctx.mru_buffers.to_vec();
            if let Some(active) = ctx.active_buffer
                && ordered.len() >= 2
                && ordered[0].id == active.id
            {
                ordered.swap(0, 1);
            }
            let mut out: Vec<RawCandidate> = ordered
                .into_iter()
                .map(|buffer| {
                    RawCandidate::new(
                        buffer.title.clone(),
                        format!("{}  {}", buffer.format.as_str(), buffer.path.display()),
                        PickerPayload::Buffer(buffer.id),
                    )
                })
                .collect();
            // Pseudo-buffers at the tail: switching to them never
            // disturbs MRU document ordering above.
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
        PickerSource::RecentFiles => ctx
            .recent_files
            .iter()
            .map(|recent| {
                RawCandidate::new(
                    recent.title.clone(),
                    format!(
                        "{} p.{}  {}",
                        recent.format,
                        recent.page + 1,
                        recent.path.display()
                    ),
                    PickerPayload::RecentFile(recent.path.clone()),
                )
            })
            .collect(),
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
                        sanitize_single_line(&format!("{indent}{}", entry.title)),
                        format!("p.{}", entry.page_idx + 1),
                        PickerPayload::Toc {
                            page_idx: entry.page_idx,
                            norm_y: entry.norm_y,
                        },
                    )
                })
                .collect()
        }
        PickerSource::Bookmarks => ctx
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
                    format!("{kind} · p.{}", bookmark.page + 1),
                    PickerPayload::Bookmark(bookmark.clone()),
                )
            })
            .collect(),
        PickerSource::Search | PickerSource::SearchBackward => Vec::new(),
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
    }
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
    use super::delete_last_word;

    #[test]
    fn delete_last_word_slices_at_char_boundaries() {
        assert_eq!(delete_last_word("foo bar"), "foo ");
        assert_eq!(delete_last_word("foo bar "), "foo ");
        assert_eq!(delete_last_word("foobar"), "");
        assert_eq!(delete_last_word(""), "");
        assert_eq!(delete_last_word("   "), "");
        // Multibyte whitespace: `..=idx` panicked here (Q1/).
        assert_eq!(delete_last_word("foo\u{00A0}bar"), "foo\u{00A0}");
        assert_eq!(delete_last_word("foo\u{2003}bar"), "foo\u{2003}");
        assert_eq!(delete_last_word("foo\u{2003}bar\u{00A0}"), "foo\u{2003}");
    }
}
