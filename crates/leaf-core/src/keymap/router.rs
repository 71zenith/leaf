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
    pub has_search_or_selection: bool,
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
