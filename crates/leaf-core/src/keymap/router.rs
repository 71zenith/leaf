use std::collections::BTreeMap;

use crate::command::CommandInvocation;
use crate::config::BindingValue;
use crate::engine::InputMode;
use crate::keymap::canonical::{
    LogicalKey, NamedKey, PressedKeyGuard, RawKeyInput, canonicalize_key,
};
use crate::keymap::trie::{KeyResolution, KeyResolver, KeyTrie};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayTier {
    None,
    /// Tier 2 Exclusive Modal (Picker / RegionSelect).
    ModalPicker,
    ModalRegionSelect,
    /// Tier 3 Scoped Focus Float (PDF peek, EPUB footnote, sys.pipe card).
    FocusedFloat {
        dismiss_on_unhandled: bool,
    },
}

#[derive(Debug, Clone)]
pub enum RouteOutcome {
    Ignored,
    ConsumedPending {
        start_which_key_seq: Option<u64>,
    },
    DispatchCommands {
        commands: Vec<CommandInvocation>,
        count: Option<u32>,
    },
    Esc,
    FloatScroll {
        delta_lines: i32,
    },
    FloatEntryStep {
        delta: i32,
    },
    FloatYank,
    FloatJump,
    FloatSideStep {
        delta: i32,
    },
    DismissFloatAndRepass,
    SwallowByFloat,
    LinkHintChar(char),
    LinkHintBackspace,
    VisualKey(String),
    MarkRegisterKey(char),
    Unbound,
}

#[derive(Debug, Default)]
pub struct InputRouter {
    pub resolver: KeyResolver,
    pub release_guard: PressedKeyGuard,
    pub ime_preedit_active: bool,
}

fn picker_confirm(secondary: bool) -> CommandInvocation {
    if secondary {
        CommandInvocation::new("picker.confirm").with_args(vec!["secondary".to_owned()])
    } else {
        CommandInvocation::new("picker.confirm")
    }
}

/// Resolve a key press while a modal picker is open into its registered
/// `picker.*` command. Configured `[keymap.picker]` bindings win (including
/// explicit `unbind = true`); unmapped tokens fall back to the built-ins below.
pub fn resolve_picker_command(
    input: &RawKeyInput,
    bindings: &BTreeMap<String, BindingValue>,
) -> Option<CommandInvocation> {
    if let Some(token) = canonicalize_key(input)
        && let Some(binding) = bindings.get(&token)
    {
        return match binding {
            BindingValue::Detailed { unbind: true, .. } => None,
            BindingValue::Command(action)
            | BindingValue::Detailed {
                cmd: Some(action),
                unbind: false,
                ..
            } => match action.as_str() {
                "cancel" => Some(CommandInvocation::new("picker.cancel")),
                "confirm" => Some(picker_confirm(false)),
                "confirm-split" => Some(picker_confirm(true)),
                "next" | "tab" => Some(CommandInvocation::new("picker.next")),
                "prev" => Some(CommandInvocation::new("picker.prev")),
                "clear-line" => Some(CommandInvocation::new("picker.clear_query")),
                "delete-word" => Some(CommandInvocation::new("picker.delete_word")),
                other => {
                    tracing::warn!(token = %token, action = %other, "unknown picker binding action");
                    None
                }
            },
            BindingValue::Detailed { cmd: None, .. } | BindingValue::Chain(_) => None,
        };
    }

    // Alt/Super-modified keys belong to the text input, not the picker.
    if input.modifiers.alt || input.modifiers.logo {
        return None;
    }

    match &input.key {
        LogicalKey::Named(NamedKey::Escape) => Some(CommandInvocation::new("picker.cancel")),
        LogicalKey::Named(NamedKey::Enter) => Some(picker_confirm(
            input.modifiers.shift || input.modifiers.control,
        )),
        LogicalKey::Named(NamedKey::Tab) => {
            Some(CommandInvocation::new(if input.modifiers.shift {
                "picker.prev"
            } else {
                "picker.next"
            }))
        }
        LogicalKey::Named(NamedKey::Up) => Some(CommandInvocation::new("picker.prev")),
        LogicalKey::Named(NamedKey::Down) => Some(CommandInvocation::new("picker.next")),
        LogicalKey::Named(NamedKey::Space) if input.modifiers.control => Some(picker_confirm(true)),
        LogicalKey::Character(s) if input.modifiers.control => {
            match s.to_ascii_lowercase().as_str() {
                "n" | "j" => Some(CommandInvocation::new("picker.next")),
                "p" | "k" => Some(CommandInvocation::new("picker.prev")),
                "u" => Some(CommandInvocation::new("picker.clear_query")),
                "w" => Some(CommandInvocation::new("picker.delete_word")),
                " " => Some(picker_confirm(true)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn single_char(s: &str) -> Option<char> {
    let mut chars = s.chars();
    let ch = chars.next()?;
    chars.next().is_none().then_some(ch)
}

impl InputRouter {
    pub fn on_unfocused(&mut self) {
        self.ime_preedit_active = false;
        self.release_guard.clear();
        self.resolver.clear();
    }

    /// `Esc` unwinding lives in `engine::surface`; the router only reports the key,
    /// so the ladder has one owner and one order.
    pub fn route_key_press(
        &mut self,
        input: &RawKeyInput,
        tier: OverlayTier,
        mode: InputMode,
        trie: &KeyTrie,
    ) -> RouteOutcome {
        if self.ime_preedit_active {
            tracing::trace!("ignoring key press during IME preedit");
            return RouteOutcome::Ignored;
        }

        let Some(token) = canonicalize_key(input) else {
            // Unbindable keys (Super chords, empty chars) must not leak pending chord state.
            tracing::trace!(
                key = ?input.key,
                modifiers = ?input.modifiers,
                "ignoring unbindable key; cleared pending chord"
            );
            self.resolver.clear();
            return RouteOutcome::Ignored;
        };
        // Held ESC unwinds exactly one tier, not every tier in one physical hold.
        if input.is_repeat && token == "ESC" {
            tracing::trace!("ignoring repeated ESC");
            return RouteOutcome::Ignored;
        }
        // Single-char submodes consume one press: autorepeat must not append hints or re-fire marks.
        if input.is_repeat
            && matches!(
                mode,
                InputMode::LinkHints | InputMode::MarkSet | InputMode::MarkJump
            )
        {
            tracing::trace!(token = %token, ?mode, "ignoring repeated submode key");
            return RouteOutcome::Ignored;
        }
        // Holding the current chord key must not re-feed the trie, which would
        // cancel the chord as unbound or fire a deeper binding.
        if input.is_repeat && self.resolver.last_pending_token() == Some(token.as_str()) {
            tracing::trace!(token = %token, "ignoring repeated chord key");
            return RouteOutcome::Ignored;
        }

        if token == "ESC" {
            tracing::trace!(?mode, ?tier, "routing ESC");
            return RouteOutcome::Esc;
        }

        match tier {
            // Picker text keys are captured before routing; anything here is not ours.
            OverlayTier::ModalPicker => RouteOutcome::Ignored,
            OverlayTier::ModalRegionSelect => RouteOutcome::Ignored,
            OverlayTier::FocusedFloat {
                dismiss_on_unhandled,
            } => match token.as_str() {
                "j" | "Down" => RouteOutcome::FloatScroll { delta_lines: 1 },
                "k" | "Up" => RouteOutcome::FloatScroll { delta_lines: -1 },
                "h" | "Left" => RouteOutcome::FloatSideStep { delta: -1 },
                "l" | "Right" => RouteOutcome::FloatSideStep { delta: 1 },
                "C-d" => RouteOutcome::FloatScroll { delta_lines: 9 },
                "C-u" => RouteOutcome::FloatScroll { delta_lines: -9 },
                "PageDown" => RouteOutcome::FloatScroll { delta_lines: 20 },
                "PageUp" => RouteOutcome::FloatScroll { delta_lines: -20 },
                "G" => RouteOutcome::FloatScroll {
                    delta_lines: 999_999,
                },
                "n" | "C-n" => RouteOutcome::FloatEntryStep { delta: 1 },
                "p" | "C-p" => RouteOutcome::FloatEntryStep { delta: -1 },
                "y" => RouteOutcome::FloatYank,
                "RET" => RouteOutcome::FloatJump,
                "q" => RouteOutcome::Esc,
                _ => {
                    if dismiss_on_unhandled {
                        RouteOutcome::DismissFloatAndRepass
                    } else {
                        RouteOutcome::SwallowByFloat
                    }
                }
            },
            OverlayTier::None => match mode {
                InputMode::Visual => {
                    if token.chars().count() == 1
                        || matches!(
                            token.as_str(),
                            "Up" | "Down"
                                | "Left"
                                | "Right"
                                | "Home"
                                | "End"
                                | "BS"
                                | "PageUp"
                                | "PageDown"
                                | "C-d"
                                | "C-u"
                                | "C-f"
                                | "C-b"
                        )
                    {
                        RouteOutcome::VisualKey(token)
                    } else {
                        RouteOutcome::Ignored
                    }
                }
                InputMode::LinkHints => {
                    if token == "BS" {
                        RouteOutcome::LinkHintBackspace
                    } else if let Some(ch) = single_char(&token) {
                        // Any single char: uppercase/digits are legal hint_chars values.
                        RouteOutcome::LinkHintChar(ch)
                    } else {
                        RouteOutcome::Ignored
                    }
                }
                InputMode::MarkSet | InputMode::MarkJump => {
                    if let Some(ch) = single_char(&token) {
                        RouteOutcome::MarkRegisterKey(ch)
                    } else {
                        // Arrows/BS/etc. are ignored, not a silent cancel.
                        RouteOutcome::Ignored
                    }
                }
                _ => match self.resolver.feed(&token, trie, mode) {
                    KeyResolution::Pending {
                        start_which_key_seq,
                    } => RouteOutcome::ConsumedPending {
                        start_which_key_seq,
                    },
                    KeyResolution::Matched { commands, count } => {
                        RouteOutcome::DispatchCommands { commands, count }
                    }
                    KeyResolution::Unbound => RouteOutcome::Unbound,
                },
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::canonical::{LogicalKey, ModifiersState, NamedKey};
    use crate::keymap::trie::TrieNode;

    fn char_key(ch: &str, is_repeat: bool) -> RawKeyInput {
        RawKeyInput {
            physical_code: None,
            key: LogicalKey::Character(ch.to_owned()),
            modifiers: ModifiersState::default(),
            is_repeat,
        }
    }

    fn named_key(named: NamedKey, is_repeat: bool) -> RawKeyInput {
        RawKeyInput {
            physical_code: None,
            key: LogicalKey::Named(named),
            modifiers: ModifiersState::default(),
            is_repeat,
        }
    }

    fn sample_trie() -> KeyTrie {
        let mut normal = TrieNode::default();
        normal.insert_sequence(
            &["j"],
            vec![CommandInvocation::new("scroll.down")],
            "down".to_owned(),
        );
        normal.insert_sequence(
            &["g", "g"],
            vec![CommandInvocation::new("nav.top")],
            "top".to_owned(),
        );
        KeyTrie {
            normal,
            welcome: TrieNode::default(),
            magnify: TrieNode::default(),
            page_map: TrieNode::default(),
            library: TrieNode::default(),
        }
    }

    #[test]
    fn ime_preedit_ignores_all_keys() {
        let trie = sample_trie();
        let mut router = InputRouter {
            ime_preedit_active: true,
            ..Default::default()
        };
        assert!(matches!(
            router.route_key_press(
                &char_key("j", false),
                OverlayTier::None,
                InputMode::Normal,
                &trie
            ),
            RouteOutcome::Ignored
        ));
        assert!(matches!(
            router.route_key_press(
                &named_key(NamedKey::Escape, false),
                OverlayTier::None,
                InputMode::Normal,
                &trie
            ),
            RouteOutcome::Ignored
        ));
    }

    #[test]
    fn autorepeat_is_suppressed_for_esc_submodes_and_pending_chord() {
        let trie = sample_trie();
        let mut router = InputRouter::default();

        assert!(matches!(
            router.route_key_press(
                &named_key(NamedKey::Escape, true),
                OverlayTier::None,
                InputMode::Normal,
                &trie
            ),
            RouteOutcome::Ignored
        ));
        assert!(matches!(
            router.route_key_press(
                &char_key("a", true),
                OverlayTier::None,
                InputMode::LinkHints,
                &trie
            ),
            RouteOutcome::Ignored
        ));
        assert!(matches!(
            router.route_key_press(
                &char_key("m", true),
                OverlayTier::None,
                InputMode::MarkSet,
                &trie
            ),
            RouteOutcome::Ignored
        ));

        // First 'g' starts a pending chord; repeated 'g' must be ignored instead of firing 'gg'.
        assert!(matches!(
            router.route_key_press(
                &char_key("g", false),
                OverlayTier::None,
                InputMode::Normal,
                &trie
            ),
            RouteOutcome::ConsumedPending { .. }
        ));
        assert!(matches!(
            router.route_key_press(
                &char_key("g", true),
                OverlayTier::None,
                InputMode::Normal,
                &trie
            ),
            RouteOutcome::Ignored
        ));
    }

    #[test]
    fn esc_routes_even_with_modal_or_float() {
        let trie = sample_trie();
        let mut router = InputRouter::default();

        assert!(matches!(
            router.route_key_press(
                &named_key(NamedKey::Escape, false),
                OverlayTier::ModalPicker,
                InputMode::Normal,
                &trie
            ),
            RouteOutcome::Esc
        ));
        assert!(matches!(
            router.route_key_press(
                &named_key(NamedKey::Escape, false),
                OverlayTier::FocusedFloat {
                    dismiss_on_unhandled: false,
                },
                InputMode::Normal,
                &trie
            ),
            RouteOutcome::Esc
        ));
    }

    #[test]
    fn normal_chord_forwarding_and_counts() {
        let trie = sample_trie();
        let mut router = InputRouter::default();

        assert!(matches!(
            router.route_key_press(
                &char_key("3", false),
                OverlayTier::None,
                InputMode::Normal,
                &trie
            ),
            RouteOutcome::ConsumedPending { .. }
        ));
        match router.route_key_press(
            &char_key("j", false),
            OverlayTier::None,
            InputMode::Normal,
            &trie,
        ) {
            RouteOutcome::DispatchCommands { commands, count } => {
                assert_eq!(count, Some(3));
                assert_eq!(commands.len(), 1);
                assert_eq!(commands[0].name, "scroll.down");
            }
            other => panic!("expected DispatchCommands, got {other:?}"),
        }

        assert!(matches!(
            router.route_key_press(
                &char_key("g", false),
                OverlayTier::None,
                InputMode::Normal,
                &trie
            ),
            RouteOutcome::ConsumedPending { .. }
        ));
        match router.route_key_press(
            &char_key("g", false),
            OverlayTier::None,
            InputMode::Normal,
            &trie,
        ) {
            RouteOutcome::DispatchCommands { commands, count } => {
                assert_eq!(count, None);
                assert_eq!(commands[0].name, "nav.top");
            }
            other => panic!("expected DispatchCommands, got {other:?}"),
        }

        assert!(matches!(
            router.route_key_press(
                &char_key("z", false),
                OverlayTier::None,
                InputMode::Normal,
                &trie
            ),
            RouteOutcome::Unbound
        ));
    }

    #[test]
    fn on_unfocused_clears_preedit_and_pending_chord_state() {
        let trie = sample_trie();
        let mut router = InputRouter::default();
        let _ = router.route_key_press(
            &char_key("g", false),
            OverlayTier::None,
            InputMode::Normal,
            &trie,
        );
        assert!(router.resolver.is_pending());
        router.ime_preedit_active = true;

        router.on_unfocused();
        assert!(!router.ime_preedit_active);
        assert!(!router.resolver.is_pending());
    }
}
