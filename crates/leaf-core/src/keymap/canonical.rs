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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawKeyInput {
    pub physical_code: Option<u32>,
    pub key: LogicalKey,
    pub modifiers: ModifiersState,
    pub is_repeat: bool,
}

/// Canonicalize a keyboard input into normalized chord token (`SPC`, `G`, `:`, `C-o`, `M-x`, ...).
pub fn canonicalize_key(input: &RawKeyInput, macos_option_as_alt: bool) -> Option<String> {
    let base = match &input.key {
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
        },
        LogicalKey::Character(s) => {
            if s.is_empty() {
                return None;
            }
            if s == " " {
                "SPC".to_owned()
            } else if input.modifiers.shift && s.len() == 1 {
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

    let alt = input.modifiers.alt || (macos_option_as_alt && input.modifiers.alt);
    if input.modifiers.control && input.modifiers.shift && base == "SPC" {
        return Some("C-SPC".to_owned());
    }
    if input.modifiers.control {
        let norm = if base.chars().count() == 1 {
            base.to_ascii_lowercase()
        } else {
            base
        };
        return Some(format!("C-{norm}"));
    }
    if alt || input.modifiers.logo {
        let norm = if base.chars().count() == 1 {
            base.to_ascii_lowercase()
        } else {
            base
        };
        return Some(format!("M-{norm}"));
    }
    if input.modifiers.shift && matches!(input.key, LogicalKey::Named(_)) {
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
