use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};

use super::{PickerCandidate, PickerContext, PickerPayload, PickerState, score_raw_candidate};
use crate::buffer::Buffer;

/// Split Ex command arguments respecting single/double quotes and backslash escapes.
fn split_ex_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut in_token = false;
    for ch in s.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            in_token = true;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            in_token = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                in_token = true;
            }
            c if c.is_whitespace() => {
                if in_token {
                    out.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            _ => {
                cur.push(ch);
                in_token = true;
            }
        }
    }
    if in_token {
        out.push(cur);
    }
    out
}

impl PickerState {
    pub(super) fn filter_ex(&mut self, ctx: &PickerContext<'_>) {
        let query_raw = self.query.trim();
        let mut results: Vec<PickerCandidate> = Vec::new();

        // Implicit page jump (`:46` or logical label) sorts first.
        if !query_raw.is_empty()
            && !query_raw.chars().any(char::is_whitespace)
            && let Some(goto_cand) = resolve_ex_page_jump(query_raw, ctx.active_buffer)
        {
            results.push(goto_cand);
        }

        if query_raw.is_empty() {
            // MRU first on empty `:`; synthesize entries for recorded strings
            // with args or goto tokens that plain spec candidates cannot represent.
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
                    invocation.args = split_ex_args(args_tail);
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
            tracing::trace!(
                has_query = false,
                raw_count = self.raw_items.len(),
                candidate_count = self.candidates.len(),
                "filtered ex picker"
            );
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

            // Only exact matches get the args tail; fuzzy rows keep their own
            // args so Enter cannot run them with another command's arguments.
            let is_exact = item.primary == cmd_token || alias_exact;
            let mut payload = item.payload.clone();
            let mut primary = item.primary.clone();
            if is_exact && !args_tail.is_empty() {
                let args = split_ex_args(args_tail);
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
                    detail: item.detail.clone(),
                    is_frequent: item.frecency_boost > 0,
                    match_indices: indices,
                    payload,
                },
            ));
        }

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.primary.cmp(&b.1.primary)));
        results.extend(scored.into_iter().map(|(_, c)| c));
        self.candidates = results;
        tracing::trace!(
            has_query = true,
            query_len = query_raw.len(),
            has_args = !args_tail.is_empty(),
            candidate_count = self.candidates.len(),
            "filtered ex picker"
        );
    }
}

fn resolve_ex_page_jump(token: &str, buffer: Option<&Buffer>) -> Option<PickerCandidate> {
    let buffer = buffer?;
    let total = buffer.page_count();
    if total == 0 {
        return None;
    }

    // Logical labels take precedence over bare page numbers.
    for (idx, label_opt) in buffer.page_labels.iter().enumerate() {
        if let Some(label) = label_opt
            && label.eq_ignore_ascii_case(token)
        {
            let physical_page = idx + 1;
            tracing::trace!(
                page_idx = idx,
                total_pages = total,
                is_label = true,
                "resolved ex page jump"
            );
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

    if let Ok(page) = token.parse::<usize>()
        && page >= 1
        && page <= total
    {
        tracing::trace!(
            page_idx = page - 1,
            total_pages = total,
            is_label = false,
            "resolved ex page jump"
        );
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

#[cfg(test)]
mod tests {
    use super::split_ex_args;

    #[test]
    fn split_ex_args_handles_quotes_escapes_and_whitespace() {
        assert_eq!(split_ex_args("page 42"), vec!["page", "42"]);
        assert_eq!(
            split_ex_args(r#""~/My Books/novel.epub""#),
            vec!["~/My Books/novel.epub"]
        );
        assert_eq!(
            split_ex_args(r#"page "/tmp/my book.wav""#),
            vec!["page", "/tmp/my book.wav"]
        );
        assert_eq!(
            split_ex_args(r"'single quoted path' plain\ with\ spaces"),
            vec!["single quoted path", "plain with spaces"]
        );
        // Interactive partial quote should preserve the token rather than failing.
        assert_eq!(split_ex_args(r#""~/My Books/wip"#), vec!["~/My Books/wip"]);
    }
}
