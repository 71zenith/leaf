use iced::keyboard::{self, Key, Modifiers, key::Named};

use leaf_core::keymap::{LogicalKey, ModifiersState, NamedKey, RawKeyInput};

pub fn to_raw_key_input(
    key: &Key,
    modifiers: Modifiers,
    physical_code: Option<u32>,
    is_repeat: bool,
) -> RawKeyInput {
    let logical = match key {
        Key::Named(named) => LogicalKey::Named(match named {
            Named::Space => NamedKey::Space,
            Named::Escape => NamedKey::Escape,
            Named::Enter => NamedKey::Enter,
            Named::Tab => NamedKey::Tab,
            Named::Backspace => NamedKey::Backspace,
            Named::ArrowUp => NamedKey::Up,
            Named::ArrowDown => NamedKey::Down,
            Named::ArrowLeft => NamedKey::Left,
            Named::ArrowRight => NamedKey::Right,
            Named::PageUp => NamedKey::PageUp,
            Named::PageDown => NamedKey::PageDown,
            Named::Home => NamedKey::Home,
            Named::End => NamedKey::End,
            Named::Delete => NamedKey::Delete,
            _ => {
                return RawKeyInput {
                    physical_code,
                    key: LogicalKey::Character(String::new()),
                    modifiers: to_modifiers_state(modifiers),
                    is_repeat,
                };
            }
        }),
        Key::Character(s) => LogicalKey::Character(s.to_string()),
        Key::Unidentified => LogicalKey::Character(String::new()),
    };

    RawKeyInput {
        physical_code,
        key: logical,
        modifiers: to_modifiers_state(modifiers),
        is_repeat,
    }
}

pub fn to_modifiers_state(m: Modifiers) -> ModifiersState {
    ModifiersState {
        shift: m.shift(),
        control: m.control(),
        alt: m.alt(),
        logo: m.logo(),
    }
}

pub fn physical_key_to_code(pk: &keyboard::key::Physical) -> Option<u32> {
    match pk {
        keyboard::key::Physical::Code(code) => Some(*code as u32),
        keyboard::key::Physical::Unidentified(_) => None,
    }
}
