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
            Named::Insert => NamedKey::Insert,
            Named::F1 => NamedKey::Function(1),
            Named::F2 => NamedKey::Function(2),
            Named::F3 => NamedKey::Function(3),
            Named::F4 => NamedKey::Function(4),
            Named::F5 => NamedKey::Function(5),
            Named::F6 => NamedKey::Function(6),
            Named::F7 => NamedKey::Function(7),
            Named::F8 => NamedKey::Function(8),
            Named::F9 => NamedKey::Function(9),
            Named::F10 => NamedKey::Function(10),
            Named::F11 => NamedKey::Function(11),
            Named::F12 => NamedKey::Function(12),
            Named::F13 => NamedKey::Function(13),
            Named::F14 => NamedKey::Function(14),
            Named::F15 => NamedKey::Function(15),
            Named::F16 => NamedKey::Function(16),
            Named::F17 => NamedKey::Function(17),
            Named::F18 => NamedKey::Function(18),
            Named::F19 => NamedKey::Function(19),
            Named::F20 => NamedKey::Function(20),
            Named::F21 => NamedKey::Function(21),
            Named::F22 => NamedKey::Function(22),
            Named::F23 => NamedKey::Function(23),
            Named::F24 => NamedKey::Function(24),
            Named::F25 => NamedKey::Function(25),
            Named::F26 => NamedKey::Function(26),
            Named::F27 => NamedKey::Function(27),
            Named::F28 => NamedKey::Function(28),
            Named::F29 => NamedKey::Function(29),
            Named::F30 => NamedKey::Function(30),
            Named::F31 => NamedKey::Function(31),
            Named::F32 => NamedKey::Function(32),
            Named::F33 => NamedKey::Function(33),
            Named::F34 => NamedKey::Function(34),
            Named::F35 => NamedKey::Function(35),
            _ => {
                tracing::trace!(?named, ?modifiers, physical_code, "unhandled named key");
                return RawKeyInput {
                    physical_code,
                    key: LogicalKey::Character(String::new()),
                    modifiers: to_modifiers_state(modifiers),
                    is_repeat,
                };
            }
        }),
        Key::Character(s) => LogicalKey::Character(s.to_string()),
        Key::Unidentified => {
            tracing::trace!(?modifiers, physical_code, "unidentified key event");
            LogicalKey::Character(String::new())
        }
    };

    RawKeyInput {
        physical_code,
        key: logical,
        modifiers: to_modifiers_state(modifiers),
        is_repeat,
    }
}

pub fn to_modifiers_state(modifiers: Modifiers) -> ModifiersState {
    ModifiersState {
        shift: modifiers.shift(),
        control: modifiers.control(),
        alt: modifiers.alt(),
        logo: modifiers.logo(),
    }
}

pub fn physical_key_to_code(physical_key: &keyboard::key::Physical) -> Option<u32> {
    match physical_key {
        keyboard::key::Physical::Code(code) => Some(*code as u32),
        keyboard::key::Physical::Unidentified(_) => None,
    }
}
