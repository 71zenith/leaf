use std::collections::HashSet;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModifiersState {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub logo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LogicalKey {
    Named(NamedKey),
    Character(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NamedKey {
    Space,
    Escape,
    Enter,
    Tab,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Delete,
    Insert,
    Function(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawKeyInput {
    pub physical_code: Option<u32>,
    pub key: LogicalKey,
    pub modifiers: ModifiersState,
    pub is_repeat: bool,
}

/// Canonicalize a keyboard input into a normalized chord token
/// (`SPC`, `G`, `:`, `C-o`, `M-x`, ...).
pub fn canonicalize_key(input: &RawKeyInput) -> Option<String> {
    canonicalize_key_parts(&input.key, &input.modifiers)
}

/// Tokenize one logical key + modifiers into canonical chord form.
/// This is the single token builder every surface (main keymap,
/// picker control bindings) must use — never hand-build tokens.
pub fn canonicalize_key_parts(key: &LogicalKey, modifiers: &ModifiersState) -> Option<String> {
    // Super/logo chords are never ours (compositor owns them); acting on
    // the plain key underneath would execute unintended bindings.
    if modifiers.logo {
        return None;
    }
    let base = match key {
        LogicalKey::Named(named) => match named {
            NamedKey::Space => "SPC".to_owned(),
            NamedKey::Escape => "ESC".to_owned(),
            NamedKey::Enter => "RET".to_owned(),
            NamedKey::Tab => "TAB".to_owned(),
            NamedKey::Backspace => "BS".to_owned(),
            NamedKey::Up => "Up".to_owned(),
            NamedKey::Down => "Down".to_owned(),
            NamedKey::Left => "Left".to_owned(),
            NamedKey::Right => "Right".to_owned(),
            NamedKey::PageUp => "PageUp".to_owned(),
            NamedKey::PageDown => "PageDown".to_owned(),
            NamedKey::Home => "Home".to_owned(),
            NamedKey::End => "End".to_owned(),
            NamedKey::Delete => "Del".to_owned(),
            NamedKey::Insert => "Ins".to_owned(),
            NamedKey::Function(n) => format!("F{n}"),
        },
        LogicalKey::Character(s) => {
            if s.is_empty() {
                return None;
            }
            if s == " " {
                "SPC".to_owned()
            } else if modifiers.shift && s.len() == 1 {
                // Canonicalize `S-g` -> `G`, preserving shifted punctuation like `:` or `<` or `>`.
                let ch = s.chars().next()?;
                if ch.is_ascii_lowercase() {
                    ch.to_ascii_uppercase().to_string()
                } else {
                    s.clone()
                }
            } else {
                s.clone()
            }
        }
    };

    let alt = modifiers.alt;
    let shift = modifiers.shift;
    // Shift is embodied in a plain delivered char (`:` for S-;), so an
    // S- marker is only added where the char alone would lose it:
    // named keys/SPC, alphabetic chars under Ctrl/Alt, and shifted
    // punctuation under Ctrl/Alt (`C-S-:` vs `C-:`).
    let named_or_spc = matches!(key, LogicalKey::Named(_)) || base == "SPC";
    let alpha_char = matches!(key, LogicalKey::Character(_))
        && base.chars().count() == 1
        && base.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
    let punct_with_mod = (modifiers.control || alt) && base.chars().count() == 1;
    let shift_marker = if shift && (named_or_spc || alpha_char || punct_with_mod) {
        "S-"
    } else {
        ""
    };
    if modifiers.control {
        let norm = if base.chars().count() == 1 {
            base.to_ascii_lowercase()
        } else {
            base
        };
        // Ctrl+Alt is distinct from Ctrl alone: C-M-x != C-x, C-M-S-x != C-S-x.
        let prefix = if alt { "C-M-" } else { "C-" };
        return Some(format!("{prefix}{shift_marker}{norm}"));
    }
    if alt {
        let norm = if base.chars().count() == 1 {
            base.to_ascii_lowercase()
        } else {
            base
        };
        return Some(format!("M-{shift_marker}{norm}"));
    }
    if shift && matches!(key, LogicalKey::Named(_)) {
        return Some(format!("S-{base}"));
    }

    Some(base)
}

/// Tracks physical key presses across modal transitions so key releases
/// from opening/closing a modal are cleanly suppressed.
#[derive(Debug, Default)]
pub struct PressedKeyGuard {
    suppressed_codes: HashSet<u32>,
}

impl PressedKeyGuard {
    pub fn suppress_on_transition(&mut self, active_codes: impl IntoIterator<Item = u32>) {
        self.suppressed_codes.extend(active_codes);
    }

    /// True while `code` is still held from a modal transition: OS
    /// autorepeat events for it must not re-fire (open/close again).
    pub fn should_ignore_repeat(&self, code: Option<u32>) -> bool {
        code.is_some_and(|c| self.suppressed_codes.contains(&c))
    }

    pub fn should_ignore_release(&mut self, code: Option<u32>) -> bool {
        let Some(c) = code else {
            return false;
        };
        self.suppressed_codes.remove(&c)
    }

    pub fn clear(&mut self) {
        self.suppressed_codes.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(key: LogicalKey, modifiers: ModifiersState) -> RawKeyInput {
        RawKeyInput {
            physical_code: None,
            key,
            modifiers,
            is_repeat: false,
        }
    }

    fn ch(s: &str) -> LogicalKey {
        LogicalKey::Character(s.to_owned())
    }

    #[test]
    fn single_modifier_tokens_unchanged() {
        let ctrl_d = ModifiersState {
            control: true,
            ..Default::default()
        };
        assert_eq!(
            canonicalize_key(&input(ch("D"), ctrl_d)).as_deref(),
            Some("C-d")
        );
        let alt_x = ModifiersState {
            alt: true,
            ..Default::default()
        };
        assert_eq!(
            canonicalize_key(&input(ch("x"), alt_x)).as_deref(),
            Some("M-x")
        );
        let shift = ModifiersState {
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            canonicalize_key(&input(ch("G"), shift)).as_deref(),
            Some("G")
        );
        assert_eq!(
            canonicalize_key(&input(ch(":"), shift)).as_deref(),
            Some(":")
        );
        assert_eq!(
            canonicalize_key(&input(LogicalKey::Named(NamedKey::Space), ctrl_d)).as_deref(),
            Some("C-SPC")
        );
    }

    #[test]
    fn shift_preserved_with_ctrl_or_alt() {
        let ctrl_shift = ModifiersState {
            control: true,
            shift: true,
            ..Default::default()
        };
        // OS delivers the already-shifted char; modifier flag also set.
        assert_eq!(
            canonicalize_key(&input(ch("G"), ctrl_shift)).as_deref(),
            Some("C-S-g")
        );
        // Lowercase char with shift flag set (test-style construction).
        assert_eq!(
            canonicalize_key(&input(ch("g"), ctrl_shift)).as_deref(),
            Some("C-S-g")
        );
        assert_eq!(
            canonicalize_key(&input(LogicalKey::Named(NamedKey::Enter), ctrl_shift)).as_deref(),
            Some("C-S-RET")
        );
        assert_eq!(
            canonicalize_key(&input(LogicalKey::Named(NamedKey::Space), ctrl_shift)).as_deref(),
            Some("C-S-SPC")
        );

        let alt_shift = ModifiersState {
            alt: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            canonicalize_key(&input(ch("X"), alt_shift)).as_deref(),
            Some("M-S-x")
        );
    }

    #[test]
    fn parts_helper_matches_picker_control_tokens() {
        // The exact forms [keymap.picker] bindings are written in.
        let ctrl = ModifiersState {
            control: true,
            ..Default::default()
        };
        let ctrl_shift = ModifiersState {
            control: true,
            shift: true,
            ..Default::default()
        };
        let cases: &[(LogicalKey, ModifiersState, Option<&str>)] = &[
            (
                LogicalKey::Named(NamedKey::Escape),
                ModifiersState::default(),
                Some("ESC"),
            ),
            (
                LogicalKey::Named(NamedKey::Enter),
                ModifiersState::default(),
                Some("RET"),
            ),
            (LogicalKey::Named(NamedKey::Enter), ctrl, Some("C-RET")),
            (
                LogicalKey::Named(NamedKey::Tab),
                ModifiersState {
                    shift: true,
                    ..Default::default()
                },
                Some("S-TAB"),
            ),
            (LogicalKey::Named(NamedKey::Space), ctrl, Some("C-SPC")),
            (
                LogicalKey::Named(NamedKey::Enter),
                ctrl_shift,
                Some("C-S-RET"),
            ),
            (ch("n"), ctrl, Some("C-n")),
            (ch("u"), ctrl, Some("C-u")),
            (ch("w"), ctrl, Some("C-w")),
            (
                ch("x"),
                ModifiersState {
                    alt: true,
                    ..Default::default()
                },
                Some("M-x"),
            ),
            (
                ch("x"),
                ModifiersState {
                    logo: true,
                    ..Default::default()
                },
                None,
            ),
        ];
        for (key, modifiers, want) in cases {
            assert_eq!(
                canonicalize_key_parts(key, modifiers).as_deref(),
                *want,
                "{key:?} {modifiers:?}"
            );
            // The RawKeyInput entry point must agree by construction.
            assert_eq!(
                canonicalize_key(&input(key.clone(), *modifiers)).as_deref(),
                *want,
                "{key:?} {modifiers:?}"
            );
        }
    }

    #[test]
    fn logo_key_is_plain_on_linux() {
        let logo = ModifiersState {
            logo: true,
            ..Default::default()
        };
        // Super/logo chords are ignored entirely (compositor's keys).
        assert_eq!(canonicalize_key(&input(ch("x"), logo)), None);
        let ctrl_shift = ModifiersState {
            control: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            canonicalize_key(&input(ch(":"), ctrl_shift)).as_deref(),
            Some("C-S-:")
        );
        // Real Alt maps to M-.
        let alt = ModifiersState {
            alt: true,
            ..Default::default()
        };
        assert_eq!(
            canonicalize_key(&input(ch("x"), alt)).as_deref(),
            Some("M-x")
        );
        // Ctrl+Alt is distinct from Ctrl alone.
        let ctrl_alt = ModifiersState {
            control: true,
            alt: true,
            ..Default::default()
        };
        assert_eq!(
            canonicalize_key(&input(ch("x"), ctrl_alt)).as_deref(),
            Some("C-M-x")
        );
        let ctrl_alt_shift = ModifiersState {
            control: true,
            alt: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            canonicalize_key(&input(ch("X"), ctrl_alt_shift)).as_deref(),
            Some("C-M-S-x")
        );
    }
}
