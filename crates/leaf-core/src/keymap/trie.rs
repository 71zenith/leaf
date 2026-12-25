use std::collections::BTreeMap;

use crate::command::CommandInvocation;
use crate::config::{BindingValue, ConfigFile};
use crate::engine::InputMode;

#[derive(Debug, Clone)]
pub struct WhichKeyEntry {
    pub key: String,
    pub label: String,
    pub is_group: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TrieNode {
    pub action: Option<Vec<CommandInvocation>>,
    pub label: Option<String>,
    pub children: BTreeMap<String, TrieNode>,
}

impl TrieNode {
    pub fn insert_sequence(
        &mut self,
        tokens: &[&str],
        action: Vec<CommandInvocation>,
        label: String,
    ) {
        let Some((&first, rest)) = tokens.split_first() else {
            self.action = Some(action);
            self.label = Some(label);
            return;
        };
        let child = self.children.entry(first.to_owned()).or_default();
        if rest.is_empty() {
            child.action = Some(action);
            child.label = Some(label);
        } else {
            child.insert_sequence(rest, action, label);
        }
    }

    pub fn remove_sequence(&mut self, tokens: &[&str]) {
        let Some((&first, rest)) = tokens.split_first() else {
            self.action = None;
            self.label = None;
            return;
        };
        let remove_child = if let Some(child) = self.children.get_mut(first) {
            if rest.is_empty() {
                child.action = None;
                child.label = None;
            } else {
                child.remove_sequence(rest);
            }
            child.action.is_none() && child.children.is_empty()
        } else {
            false
        };
        if remove_child {
            self.children.remove(first);
        }
    }

    pub fn which_key_entries(&self) -> Vec<WhichKeyEntry> {
        self.children
            .iter()
            .map(|(k, node)| {
                let is_group = !node.children.is_empty() && node.action.is_none();
                let label = if is_group {
                    group_label(k)
                } else {
                    node.label.clone().unwrap_or_else(|| "+prefix".to_owned())
                };
                WhichKeyEntry {
                    key: k.clone(),
                    label,
                    is_group,
                }
            })
            .collect()
    }
}

/// Human-friendly group name for a keymap prefix token (`"SPC"`, `"a"`, `"w"`, ...).
pub fn group_hint(key: &str) -> Option<&'static str> {
    match key {
        "SPC" => Some("leader"),
        "a" => Some("audio"),
        "e" => Some("session"),
        "h" => Some("highlight"),
        "o" => Some("ocr"),
        "w" => Some("window"),
        "f" => Some("file"),
        "t" => Some("toggle"),
        "u" => Some("ui"),
        "s" => Some("search/yank"),
        "q" => Some("quit"),
        "g" => Some("goto"),
        _ => None,
    }
}

fn group_label(key: &str) -> String {
    match group_hint(key) {
        Some(hint) => format!("+{hint}"),
        None => format!("+{key}"),
    }
}

#[derive(Debug, Clone)]
pub struct KeyTrie {
    pub normal: TrieNode,
    pub welcome: TrieNode,
    pub magnify: TrieNode,
    pub page_map: TrieNode,
    pub library: TrieNode,
}

impl KeyTrie {
    pub fn from_config(cfg: &ConfigFile) -> Self {
        fn build(
            global: &BTreeMap<String, BindingValue>,
            mode: &BTreeMap<String, BindingValue>,
            chains: &BTreeMap<String, Vec<String>>,
        ) -> TrieNode {
            let mut root = TrieNode::default();
            // Global layer first: mode bindings overwrite (or unbind) on collision.
            for (seq, binding_value) in global.iter().chain(mode.iter()) {
                let tokens: Vec<&str> = seq.split_whitespace().collect();
                if tokens.is_empty() {
                    tracing::warn!(seq = %seq, "dropping empty keymap sequence");
                    continue;
                }
                if matches!(binding_value, BindingValue::Detailed { unbind: true, .. }) {
                    root.remove_sequence(&tokens);
                    continue;
                }
                if let Some((invocations, label)) = resolve_binding(binding_value, chains) {
                    root.insert_sequence(&tokens, invocations, label);
                } else {
                    tracing::warn!(seq = %seq, "dropping invalid keymap binding");
                }
            }
            root
        }
        let g = &cfg.keymap.global;
        let trie = Self {
            normal: build(g, &cfg.keymap.normal, &cfg.chains),
            welcome: build(g, &cfg.keymap.welcome, &cfg.chains),
            // Magnify and PageMap have their own minimal maps; the global leader does not leak in.
            magnify: build(&BTreeMap::new(), &cfg.keymap.magnify, &cfg.chains),
            page_map: build(&BTreeMap::new(), &cfg.keymap.page_map, &cfg.chains),
            library: build(g, &cfg.keymap.library, &cfg.chains),
        };
        trie.warn_shadowed_bindings();
        trie
    }

    /// Startup warnings for bindings that can never fire: an action that is also
    /// a chord prefix (action wins), and root digit bindings 1-9 (parsed as counts).
    fn warn_shadowed_bindings(&self) {
        fn walk(node: &TrieNode, path: &mut Vec<String>, mode: &str) {
            if node.action.is_some() && !node.children.is_empty() {
                tracing::warn!(
                    mode,
                    binding = path.join(" "),
                    "binding is shadowed by its own action (longer chord unreachable)"
                );
            }
            for (key, child) in &node.children {
                path.push(key.clone());
                walk(child, path, mode);
                path.pop();
            }
        }
        for (mode, root) in [
            ("normal", &self.normal),
            ("welcome", &self.welcome),
            ("magnify", &self.magnify),
            ("page_map", &self.page_map),
            ("library", &self.library),
        ] {
            walk(root, &mut Vec::new(), mode);
            for digit in ["1", "2", "3", "4", "5", "6", "7", "8", "9"] {
                if root.children.contains_key(digit) {
                    tracing::warn!(
                        mode,
                        binding = digit,
                        "digit binding unreachable (leading digits are counts)"
                    );
                }
            }
        }
    }

    pub fn root_for_mode(&self, mode: InputMode) -> &TrieNode {
        match mode {
            InputMode::Welcome => &self.welcome,
            InputMode::Magnify => &self.magnify,
            InputMode::PageMap => &self.page_map,
            InputMode::Library => &self.library,
            _ => &self.normal,
        }
    }
}

fn resolve_binding(
    binding_value: &BindingValue,
    chains: &BTreeMap<String, Vec<String>>,
) -> Option<(Vec<CommandInvocation>, String)> {
    match binding_value {
        BindingValue::Command(cmd) => {
            let chain_key = cmd.strip_prefix("chain:").unwrap_or(cmd);
            if let Some(chain_cmds) = chains.get(chain_key) {
                let invocations = parse_chain(chain_cmds);
                return Some((invocations, chain_key.to_owned()));
            }
            let invocation = parse_cmd_string(cmd)?;
            let label = invocation.name.clone();
            Some((vec![invocation], label))
        }
        BindingValue::Chain(cmds) => {
            let invocations = parse_chain(cmds);
            if invocations.is_empty() {
                None
            } else {
                let label = cmds.join(" -> ");
                Some((invocations, label))
            }
        }
        BindingValue::Detailed {
            cmd,
            args,
            desc,
            unbind,
            ..
        } => {
            if *unbind {
                return None;
            }
            let cmd_name = cmd.as_deref()?;
            let canonical_name = crate::command::CommandRegistry::canonical_name(cmd_name);
            if canonical_name.is_none() {
                tracing::warn!(cmd = cmd_name, "keymap binding names unknown command");
            }
            let canonical = canonical_name.unwrap_or(cmd_name);
            let invocation = CommandInvocation::new(canonical).with_args(args.clone());
            let label = desc.clone().unwrap_or_else(|| canonical.to_owned());
            Some((vec![invocation], label))
        }
    }
}

fn parse_chain(cmds: &[String]) -> Vec<CommandInvocation> {
    cmds.iter().filter_map(|c| parse_cmd_string(c)).collect()
}

fn parse_cmd_string(raw: &str) -> Option<CommandInvocation> {
    let mut parts = raw.split_whitespace();
    let name = parts.next()?;
    // Resolve aliases to canonical names: picker-only translation would not execute bindings.
    let canonical = crate::command::CommandRegistry::canonical_name(name);
    if canonical.is_none() {
        tracing::warn!(cmd = name, "keymap binding names unknown command");
    }
    let name = canonical.unwrap_or(name);
    let args: Vec<String> = parts.map(str::to_owned).collect();
    Some(CommandInvocation::new(name).with_args(args))
}

#[derive(Debug, Clone)]
pub enum KeyResolution {
    /// Numeric digit accumulated or prefix chord entered; optionally schedule `which-key`.
    Pending { start_which_key_seq: Option<u64> },
    /// Leaf sequence matched; execute commands with optional count.
    Matched {
        commands: Vec<CommandInvocation>,
        count: Option<u32>,
    },
    /// Unbound key (any pending chord/count was cleared).
    Unbound,
}

#[derive(Debug, Default)]
pub struct KeyResolver {
    pending_count: Option<u32>,
    pending_tokens: Vec<String>,
    pending_entries: Vec<WhichKeyEntry>,
    seq_id: u64,
    which_key_visible: bool,
}

impl KeyResolver {
    pub fn pending_count(&self) -> Option<u32> {
        self.pending_count
    }

    pub fn is_pending(&self) -> bool {
        !self.pending_tokens.is_empty() || self.pending_count.is_some()
    }

    pub fn active_which_key(&self) -> Option<(&[String], &[WhichKeyEntry])> {
        if self.which_key_visible && !self.pending_entries.is_empty() {
            Some((&self.pending_tokens, &self.pending_entries))
        } else {
            None
        }
    }

    pub fn last_pending_token(&self) -> Option<&str> {
        self.pending_tokens.last().map(|s| s.as_str())
    }

    pub fn pending_display(&self) -> Option<String> {
        let chord = if self.pending_tokens.is_empty() {
            None
        } else {
            Some(self.pending_tokens.join(" "))
        };
        match (self.pending_count, chord) {
            (Some(c), Some(ch)) => Some(format!("{c} {ch}")),
            (Some(c), None) => Some(c.to_string()),
            (None, Some(ch)) => Some(ch),
            (None, None) => None,
        }
    }

    pub fn clear(&mut self) -> bool {
        let had = self.is_pending() || self.which_key_visible;
        self.pending_count = None;
        self.pending_tokens.clear();
        self.pending_entries.clear();
        self.which_key_visible = false;
        self.seq_id += 1;
        had
    }

    pub fn on_which_key_timer(&mut self, seq_id: u64) -> bool {
        if seq_id == self.seq_id && !self.pending_entries.is_empty() {
            self.which_key_visible = true;
            true
        } else {
            false
        }
    }

    pub fn feed(&mut self, token: &str, trie: &KeyTrie, mode: InputMode) -> KeyResolution {
        // Numeric count prefix before entering a chord.
        if self.pending_tokens.is_empty()
            && token.len() == 1
            && let Some(ch) = token.chars().next()
            && ch.is_ascii_digit()
            && (ch != '0' || self.pending_count.is_some())
        {
            let digit = (ch as u8 - b'0') as u32;
            let next = self
                .pending_count
                .unwrap_or(0)
                .saturating_mul(10)
                .saturating_add(digit)
                .min(99_999);
            self.pending_count = Some(next);
            tracing::trace!(token, count = next, "accumulated key count prefix");
            return KeyResolution::Pending {
                start_which_key_seq: None,
            };
        }

        let root = trie.root_for_mode(mode);
        let mut cursor = root;
        for prev in &self.pending_tokens {
            let Some(next) = cursor.children.get(prev) else {
                tracing::trace!(token, prev = %prev, ?mode, "pending chord invalidated; unbound");
                self.clear();
                return KeyResolution::Unbound;
            };
            cursor = next;
        }

        let Some(target) = cursor.children.get(token) else {
            tracing::trace!(token, ?mode, pending = ?self.pending_tokens, "keymap token unbound");
            self.clear();
            return KeyResolution::Unbound;
        };

        if let Some(cmds) = &target.action {
            let count = self.pending_count.take();
            let cmds_cloned = cmds.clone();
            tracing::trace!(
                token,
                ?mode,
                count = ?count,
                commands = ?cmds_cloned.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
                "keymap chord matched"
            );
            self.pending_tokens.clear();
            self.pending_entries.clear();
            self.which_key_visible = false;
            self.seq_id += 1;
            return KeyResolution::Matched {
                commands: cmds_cloned,
                count,
            };
        }

        if !target.children.is_empty() {
            self.pending_tokens.push(token.to_owned());
            self.pending_entries = target.which_key_entries();
            self.seq_id += 1;
            let seq = self.seq_id;
            tracing::trace!(
                token,
                ?mode,
                pending = ?self.pending_tokens,
                seq,
                "keymap chord pending"
            );
            // Always return the new seq: the app re-arms the hide timer for the deepened
            // chord, and a stale-seq hide would be ignored so the popup never hides.
            return KeyResolution::Pending {
                start_which_key_seq: Some(seq),
            };
        }

        tracing::trace!(
            token,
            ?mode,
            "keymap node has no action or children; unbound"
        );
        self.clear();
        KeyResolution::Unbound
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::InputMode;

    fn trie_with(bindings: &[(&[&str], &str)]) -> KeyTrie {
        let mut root = TrieNode::default();
        for (seq, cmd) in bindings {
            root.insert_sequence(seq, vec![CommandInvocation::new(*cmd)], (*cmd).to_owned());
        }
        KeyTrie {
            normal: root,
            welcome: TrieNode::default(),
            magnify: TrieNode::default(),
            page_map: TrieNode::default(),
            library: TrieNode::default(),
        }
    }

    // Documented semantics (warned at load): root digits 1-9 are unreachable
    // (counts win) and a prefix binding fires immediately, shadowing the chord.
    #[test]
    fn digit_bindings_are_shadowed_by_counts() {
        let trie = trie_with(&[(&["1"], "view.zoom_in")]);
        let mut resolver = KeyResolver::default();
        match resolver.feed("1", &trie, InputMode::Normal) {
            KeyResolution::Pending { .. } => {}
            other => panic!("digit must start a count, got {other:?}"),
        }
        assert_eq!(resolver.pending_count(), Some(1));
    }

    #[test]
    fn prefix_action_fires_immediately() {
        let trie = trie_with(&[(&["g"], "nav.goto_first"), (&["g", "g"], "view.zoom_in")]);
        let mut resolver = KeyResolver::default();
        match resolver.feed("g", &trie, InputMode::Normal) {
            KeyResolution::Matched { commands, .. } => {
                assert_eq!(commands[0].name, "nav.goto_first");
            }
            other => panic!("prefix binding must fire immediately, got {other:?}"),
        }
    }

    #[test]
    fn mode_unbind_removes_inherited_global_binding() {
        let cfg = crate::config::Config::from_toml_str(
            Some(
                "[keymap.global]\n\"SPC f f\" = \"picker.files\"\n[keymap.normal]\n\"SPC f f\" = { unbind = true }\n",
            ),
            None,
        )
        .unwrap();
        let trie = KeyTrie::from_config(&cfg.raw);
        let mut resolver = KeyResolver::default();
        assert!(matches!(
            resolver.feed("SPC", &trie, InputMode::Normal),
            KeyResolution::Pending { .. } | KeyResolution::Unbound
        ));
        let _ = resolver.feed("f", &trie, InputMode::Normal);
        assert!(matches!(
            resolver.feed("f", &trie, InputMode::Normal),
            KeyResolution::Unbound
        ));

        let mut other = KeyResolver::default();
        assert!(matches!(
            other.feed("SPC", &trie, InputMode::Welcome),
            KeyResolution::Pending { .. }
        ));
        assert!(matches!(
            other.feed("f", &trie, InputMode::Welcome),
            KeyResolution::Pending { .. }
        ));
        assert!(matches!(
            other.feed("f", &trie, InputMode::Welcome),
            KeyResolution::Matched { commands, .. } if commands[0].name == "picker.files"
        ));
    }
}
