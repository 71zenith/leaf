use crate::command::CommandInvocation;
use crate::engine::InputMode;
use crate::keymap::canonical::{PressedKeyGuard, RawKeyInput, canonicalize_key};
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
pub enum EscAction {
    ClosePickerAndRestore,
    CloseFocusedFloat,
    CancelPendingChord,
    ExitSubmodeToNormal,
    ClearSearchOrSelection,
    NoOp,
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
    Esc(EscAction),
    ForwardToModalPicker,
    FloatScroll {
        delta_lines: i32,
    },
    FloatEntryStep {
        delta: i32,
    },
    FloatYank,
    FloatJump,
    DismissFloatAndRepass,
    SwallowByFloat,
    LinkHintChar(char),
    LinkHintBackspace,
    VisualKey(String),
    MarkRegisterKey(char),
    Unbound {
        redraw_dirty: bool,
    },
}

#[derive(Debug, Default)]
pub struct InputRouter {
    pub resolver: KeyResolver,
    pub release_guard: PressedKeyGuard,
    pub ime_preedit_active: bool,
    pub has_search_or_selection: bool,
}

impl InputRouter {
    pub fn on_unfocused(&mut self) {
        self.ime_preedit_active = false;
        self.release_guard.clear();
        self.resolver.clear();
    }

    /// Deterministic 5-step `Esc` unwind (`SPEC.md` §7.1):
    /// 1. Close Unified Picker (restore pre-preview scroll)
    pub fn resolve_escape(&mut self, tier: OverlayTier, mode: InputMode) -> EscAction {
        if self.ime_preedit_active {
            return EscAction::NoOp;
        }
        if matches!(tier, OverlayTier::ModalPicker) {
            self.resolver.clear();
            return EscAction::ClosePickerAndRestore;
        }
        if matches!(tier, OverlayTier::FocusedFloat { .. }) {
            return EscAction::CloseFocusedFloat;
        }
        if self.resolver.is_pending() {
            self.resolver.clear();
            return EscAction::CancelPendingChord;
        }
        if matches!(
            mode,
            InputMode::Magnify
                | InputMode::RegionSelect
                | InputMode::LinkHints
                | InputMode::MarkSet
                | InputMode::MarkJump
                | InputMode::Visual
        ) {
            return EscAction::ExitSubmodeToNormal;
        }
        if self.has_search_or_selection {
            return EscAction::ClearSearchOrSelection;
        }
        EscAction::NoOp
    }

    pub fn route_key_press(
        &mut self,
        input: &RawKeyInput,
        tier: OverlayTier,
        mode: InputMode,
        trie: &KeyTrie,
    ) -> RouteOutcome {
        if self.ime_preedit_active {
            return RouteOutcome::Ignored;
        }

        let Some(token) = canonicalize_key(input) else {
            // Unbindable keys (F-keys now canonicalize; Super chords and
            // empty chars land here) must not leak pending chord state.
            self.resolver.clear();
            return RouteOutcome::Ignored;
        };
        // Held ESC must unwind exactly one tier, not autorepeat through
        // picker -> chord -> submode -> selection in one physical hold.
        if input.is_repeat && token == "ESC" {
            return RouteOutcome::Ignored;
        }
        // Single-char entry submodes consume exactly one press: OS
        // autorepeat must not append hint chars or re-fire registers.
        if input.is_repeat
            && matches!(
                mode,
                InputMode::LinkHints | InputMode::MarkSet | InputMode::MarkJump
            )
        {
            return RouteOutcome::Ignored;
        }
        // Holding the current chord key (e.g. SPC waiting for which-key)
        // must not re-feed it into the trie (which would cancel the
        // chord as unbound or fire a deeper binding).
        if input.is_repeat && self.resolver.last_pending_token() == Some(token.as_str()) {
            return RouteOutcome::Ignored;
        }

        if token == "ESC" {
            let esc = self.resolve_escape(tier, mode);
            return RouteOutcome::Esc(esc);
        }

        match tier {
            OverlayTier::ModalPicker => RouteOutcome::ForwardToModalPicker,
            OverlayTier::ModalRegionSelect => RouteOutcome::Ignored,
            OverlayTier::FocusedFloat {
                dismiss_on_unhandled,
            } => match token.as_str() {
                "j" | "Down" => RouteOutcome::FloatScroll { delta_lines: 1 },
                "k" | "Up" => RouteOutcome::FloatScroll { delta_lines: -1 },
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
                "q" => RouteOutcome::Esc(EscAction::CloseFocusedFloat),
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
                    } else if token.chars().count() == 1 {
                        // Any single char the hint alphabet may contain
                        // (uppercase/digits are legal hint_chars values).
                        RouteOutcome::LinkHintChar(token.chars().next().unwrap())
                    } else {
                        RouteOutcome::Ignored
                    }
                }
                InputMode::MarkSet | InputMode::MarkJump => {
                    if token.chars().count() == 1 {
                        let ch = token.chars().next().unwrap();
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
                    KeyResolution::Unbound { redraw_dirty } => {
                        RouteOutcome::Unbound { redraw_dirty }
                    }
                },
            },
        }
    }
}
