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
            let vis = self.visible_rows.max(1);
            self.scroll_offset = self
                .scroll_offset
                .min(self.candidates.len().saturating_sub(vis));
            if self.selected < self.scroll_offset {
                self.scroll_offset = self.selected;
            } else if self.selected >= self.scroll_offset + vis {
                self.scroll_offset = self.selected + 1 - vis;
            }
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
        let vis = self.visible_rows.max(1);
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + vis {
            self.scroll_offset = self.selected + 1 - vis;
        }
        true
    }

    pub fn visible_slice(&self) -> (usize, &[PickerCandidate]) {
        if self.candidates.is_empty() {
            return (0, &[]);
        }
        let vis = self.visible_rows.max(1);
        // Backfill the window after shrink: clamp to `len - ROWS`, not
        // `len - 1`, so the tail does not render as a single row (B-PK4).
        let start = self
            .scroll_offset
            .min(self.candidates.len().saturating_sub(vis));
        let end = (start + vis).min(self.candidates.len());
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

        let q = self.query.trim();
        if q.is_empty() {
            self.candidates = self
                .raw_items
                .iter()
                .map(|r| PickerCandidate {
                    primary: r.primary.clone(),
                    marginalia: r.marginalia.clone(),
                    match_indices: Vec::new(),
                    payload: r.payload.clone(),
                })
                .collect();
            return;
        }

        let pattern = Pattern::parse(q, CaseMatching::Smart, Normalization::Smart);
        let mut buf = Vec::new();
        let mut scored: Vec<(i64, PickerCandidate)> = Vec::new();

        for item in &self.raw_items {
            let mut primary_indices = Vec::new();
            let p_hay = Utf32Str::new(&item.primary, &mut buf);
            let p_score = pattern.indices(p_hay, &mut self.matcher, &mut primary_indices);

            let m_score = if p_score.is_none() && !item.marginalia.is_empty() {
                let m_hay = Utf32Str::new(&item.marginalia, &mut buf);
                pattern.score(m_hay, &mut self.matcher)
            } else {
                None
            };

            // Weight primary label matches significantly higher than Marginalia.
            let total_score = match (p_score, m_score) {
                (Some(ps), _) => (ps as i64) * 10 + 10_000,
                (None, Some(ms)) => ms as i64,
                (None, None) => continue,
            };

            primary_indices.sort_unstable();
            primary_indices.dedup();

            scored.push((
                total_score,
                PickerCandidate {
                    primary: item.primary.clone(),
                    marginalia: item.marginalia.clone(),
                    match_indices: primary_indices,
                    payload: item.payload.clone(),
                },
            ));
        }

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.primary.cmp(&b.1.primary)));
        self.candidates = scored.into_iter().map(|(_, c)| c).collect();
    }

    fn filter_ex(&mut self, ctx: &PickerContext<'_>) {
        let q_raw = self.query.trim();
        let mut results: Vec<PickerCandidate> = Vec::new();

        // Check for implicit `:46` or logical label jump at the top.
        if !q_raw.is_empty()
            && !q_raw.chars().any(char::is_whitespace)
            && let Some(goto_cand) = resolve_ex_page_jump(q_raw, ctx.active_buffer)
        {
            results.push(goto_cand);
        }

        if q_raw.is_empty() {
            // Empty `:` sorts MRU Ex commands to the top. Synthesize entries
            // for recorded MRU strings carrying args/goto tokens (B-PK2),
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
                synthesized.push(PickerCandidate {
                    primary,
                    marginalia: item.marginalia.clone(),
                    match_indices: Vec::new(),
                    payload,
                });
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
                    .map(|r| PickerCandidate {
                        primary: r.primary,
                        marginalia: r.marginalia,
                        match_indices: Vec::new(),
                        payload: r.payload,
                    }),
            );
            self.candidates = results;
            return;
        }

        let (cmd_token, args_tail) = match q_raw.split_once(char::is_whitespace) {
            Some((head, tail)) => (head, tail.trim()),
            None => (q_raw, ""),
        };

        let pattern = Pattern::parse(cmd_token, CaseMatching::Smart, Normalization::Smart);
        let mut buf = Vec::new();
        let mut scored: Vec<(i64, PickerCandidate)> = Vec::new();

        for item in &self.raw_items {
            let mut indices = Vec::new();
            let hay = Utf32Str::new(&item.primary, &mut buf);
            let p_score = pattern.indices(hay, &mut self.matcher, &mut indices);
            let m_score = if p_score.is_none() && !item.marginalia.is_empty() {
                let m_hay = Utf32Str::new(&item.marginalia, &mut buf);
                pattern.score(m_hay, &mut self.matcher)
            } else {
                None
            };

            let mut score = match (p_score, m_score) {
                (Some(ps), _) => (ps as i64) * 10 + 10_000,
                (None, Some(ms)) => ms as i64,
                (None, None) => continue,
            };

            if item.primary == cmd_token {
                score += 50_000;
            } else if item
                .marginalia
                .split_whitespace()
                .any(|tok| tok.strip_prefix(':') == Some(cmd_token))
            {
                score += 45_000;
            }
            if let Some(mru) = item.mru_rank {
                score += (500i64 - mru as i64).max(0);
            }

            // Only the exact command receives the args tail (B-PK3); fuzzy
            // matches keep their own args/labels so Enter on a non-exact row
            // cannot execute it with another command's args.
            let is_exact = item.primary == cmd_token
                || item
                    .marginalia
                    .split_whitespace()
                    .any(|tok| tok.strip_prefix(':') == Some(cmd_token));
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
                    *record_ex_mru = Some(q_raw.to_owned());
                    primary = format!("{} {}", invocation.name, args_tail);
                }
            }

            indices.sort_unstable();
            indices.dedup();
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
pub fn resolve_ex_page_jump(token: &str, buf: Option<&Buffer>) -> Option<PickerCandidate> {
    let buf = buf?;
    let total = buf.page_count();
    if total == 0 {
        return None;
    }

    // 1. Check logical page labels first (case-insensitive exact match).
    for (idx, lbl_opt) in buf.page_labels.iter().enumerate() {
        if let Some(lbl) = lbl_opt
            && lbl.eq_ignore_ascii_case(token)
        {
            let phys = idx + 1;
            return Some(PickerCandidate {
                primary: format!("Jump to p.{lbl} (physical {phys})"),
                marginalia: format!("{phys}/{total}"),
                match_indices: Vec::new(),
                payload: PickerPayload::Goto {
                    page_idx: idx as u32,
                    norm_y: 0.0,
                    record_ex_mru: Some(token.to_owned()),
                },
            });
        }
    }

    // 2. Fallback to bare 1-based physical page integer.
    if let Ok(p) = token.parse::<usize>()
        && p >= 1
        && p <= total
    {
        return Some(PickerCandidate {
            primary: format!("Jump to p.{p}"),
            marginalia: format!("{p}/{total}"),
            match_indices: Vec::new(),
            payload: PickerPayload::Goto {
                page_idx: (p - 1) as u32,
                norm_y: 0.0,
                record_ex_mru: Some(token.to_owned()),
            },
        });
    }

    None
}

fn build_raw_candidates(source: PickerSource, ctx: &PickerContext<'_>) -> Vec<RawCandidate> {
    match source {
        PickerSource::Commands | PickerSource::ExCommand => {
            // Map command name -> first keybinding chord for Marginalia display.
            let mut key_by_cmd: HashMap<&str, String> = HashMap::new();
            for (seq, val) in &ctx.config.raw.keymap.normal {
                let cmd_name = match val {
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
            // on empty `:` (B-PK2). Keep the earliest rank per token.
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
                    RawCandidate {
                        primary: spec.name.to_owned(),
                        marginalia,
                        mru_rank,
                        payload: PickerPayload::Command {
                            invocation: CommandInvocation::new(spec.name),
                            record_ex_mru: Some(spec.name.to_owned()),
                        },
                    }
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
                .map(|b| RawCandidate {
                    primary: b.title.clone(),
                    marginalia: format!("{}  {}", b.format.as_str(), b.path.display()),
                    mru_rank: None,
                    payload: PickerPayload::Buffer(b.id),
                })
                .collect();
            // Pseudo-buffers at the tail: switching to them never
            // disturbs MRU document ordering above.
            out.push(RawCandidate {
                primary: "Library".to_owned(),
                marginalia: "leaf  library".to_owned(),
                mru_rank: None,
                payload: PickerPayload::Library,
            });
            out.push(RawCandidate {
                primary: "Welcome".to_owned(),
                marginalia: "leaf  welcome screen".to_owned(),
                mru_rank: None,
                payload: PickerPayload::Welcome,
            });
            out
        }
        PickerSource::RecentFiles => ctx
            .recent_files
            .iter()
            .map(|rf| RawCandidate {
                primary: rf.title.clone(),
                marginalia: format!("{} p.{}  {}", rf.format, rf.page + 1, rf.path.display()),
                mru_rank: None,
                payload: PickerPayload::RecentFile(rf.path.clone()),
            })
            .collect(),
        PickerSource::Toc => {
            let Some(buf) = ctx.active_buffer else {
                return Vec::new();
            };
            buf.toc
                .iter()
                .map(|entry| {
                    let indent = "  ".repeat(entry.depth.min(6));
                    RawCandidate {
                        primary: sanitize_single_line(&format!("{indent}{}", entry.title)),
                        marginalia: format!("p.{}", entry.page_idx + 1),
                        mru_rank: None,
                        payload: PickerPayload::Toc {
                            page_idx: entry.page_idx,
                            norm_y: entry.norm_y,
                        },
                    }
                })
                .collect()
        }
        PickerSource::Bookmarks => ctx
            .bookmarks
            .iter()
            .map(|bm| {
                let kind = if bm.is_local() { "local" } else { "global" };
                let primary = if bm.is_local() {
                    format!("[{}] {}", bm.register, bm.label)
                } else {
                    format!("[{}] {} — {}", bm.register, bm.title, bm.label)
                };
                RawCandidate {
                    primary: sanitize_single_line(&primary),
                    marginalia: format!("{kind} · p.{}", bm.page + 1),
                    mru_rank: None,
                    payload: PickerPayload::Bookmark(bm.clone()),
                }
            })
            .collect(),
        PickerSource::Search | PickerSource::SearchBackward => Vec::new(),
        PickerSource::Yanks => ctx
            .yank_ring
            .iter()
            .map(|text| {
                let single_line = sanitize_single_line(text);
                RawCandidate {
                    primary: single_line,
                    marginalia: format!("{} chars", text.chars().count()),
                    mru_rank: None,
                    payload: PickerPayload::Yank(text.clone()),
                }
            })
            .collect(),
    }
}

fn sanitize_single_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn build_search_picker_candidates(hits: &[SearchHit]) -> Vec<PickerCandidate> {
    hits.iter()
        .map(|h| PickerCandidate {
            primary: sanitize_single_line(&h.snippet),
            marginalia: format!("p.{}", h.page_idx + 1),
            match_indices: Vec::new(),
            payload: PickerPayload::SearchHit {
                page_idx: h.page_idx,
                norm_y: h.norm_y,
                hit_idx: h.hit_idx,
            },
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
        // Multibyte whitespace: `..=idx` panicked here (Q1/B-PAN1).
        assert_eq!(delete_last_word("foo\u{00A0}bar"), "foo\u{00A0}");
        assert_eq!(delete_last_word("foo\u{2003}bar"), "foo\u{2003}");
        assert_eq!(delete_last_word("foo\u{2003}bar\u{00A0}"), "foo\u{2003}");
    }
}
