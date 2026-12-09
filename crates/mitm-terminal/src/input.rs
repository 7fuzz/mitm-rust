use alacritty_terminal::term::TermMode;
use egui::{Key, Modifiers};

fn modifier_param(m: Modifiers) -> u8 {
    1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8
}

pub(crate) fn key_bytes(key: Key, m: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let csi_letter = |letter: char| -> Vec<u8> {
        if modifier_param(m) > 1 {
            format!("\x1b[1;{}{letter}", modifier_param(m)).into_bytes()
        } else if app_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    };
    let csi_tilde = |n: u8| -> Vec<u8> {
        if modifier_param(m) > 1 {
            format!("\x1b[{n};{}~", modifier_param(m)).into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    let bytes = match key {
        Key::Enter => b"\r".to_vec(),
        Key::Backspace if m.ctrl => vec![0x08],
        Key::Backspace => vec![0x7f],
        Key::Tab if m.shift => b"\x1b[Z".to_vec(),
        Key::Tab => b"\t".to_vec(),
        Key::Escape => vec![0x1b],
        Key::ArrowUp => csi_letter('A'),
        Key::ArrowDown => csi_letter('B'),
        Key::ArrowRight => csi_letter('C'),
        Key::ArrowLeft => csi_letter('D'),
        Key::Home => csi_letter('H'),
        Key::End => csi_letter('F'),
        Key::Insert => csi_tilde(2),
        Key::Delete => csi_tilde(3),
        Key::PageUp => csi_tilde(5),
        Key::PageDown => csi_tilde(6),
        Key::F1 => b"\x1bOP".to_vec(),
        Key::F2 => b"\x1bOQ".to_vec(),
        Key::F3 => b"\x1bOR".to_vec(),
        Key::F4 => b"\x1bOS".to_vec(),
        Key::F5 => csi_tilde(15),
        Key::F6 => csi_tilde(17),
        Key::F7 => csi_tilde(18),
        Key::F8 => csi_tilde(19),
        Key::F9 => csi_tilde(20),
        Key::F10 => csi_tilde(21),
        Key::F11 => csi_tilde(23),
        Key::F12 => csi_tilde(24),
        _ if m.ctrl && !m.shift => {
            let name = key.name();
            let letter = name.chars().next().filter(|c| name.len() == 1 && c.is_ascii_alphabetic())?;
            vec![letter.to_ascii_uppercase() as u8 - b'A' + 1]
        }
        _ => return None,
    };
    Some(if m.alt { [&[0x1b][..], &bytes].concat() } else { bytes })
}

pub(crate) enum ClipboardAction {
    Copy,
    CopyAndClear,
    Paste,
    /// The key's work is done elsewhere, so it must not reach the shell as a control byte.
    Ignore,
}

/// Windows Terminal's rules: Ctrl+C copies when something is selected and otherwise interrupts; Ctrl+V pastes.
/// Pastes from Ctrl+V and Ctrl+Shift+V arrive as `Event::Paste`, so those keys only need swallowing.
pub(crate) fn clipboard_action(key: Key, m: Modifiers, has_selection: bool) -> Option<ClipboardAction> {
    match key {
        Key::C if m.ctrl && m.shift => Some(ClipboardAction::Copy),
        Key::C if m.ctrl && has_selection => Some(ClipboardAction::CopyAndClear),
        Key::V if m.ctrl => Some(ClipboardAction::Ignore),
        Key::Insert if m.shift && !m.ctrl => Some(ClipboardAction::Paste),
        _ => None,
    }
}

/// egui-winit turns Ctrl+X into `Event::Cut` and drops the key itself, so programs that use Ctrl+X (nano's exit)
/// would never see it. It is sent on as the control byte unless the key event arrived as well.
pub(crate) fn cut_is_ctrl_x(m: Modifiers, key_event_arrived: bool) -> bool {
    m.ctrl && !m.shift && !m.alt && !key_event_arrived
}

pub(crate) fn paste_payload(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers::NONE;

    #[test]
    fn ctrl_letters_become_control_bytes() {
        assert_eq!(key_bytes(Key::C, Modifiers::CTRL, TermMode::empty()), Some(vec![0x03]));
        assert_eq!(key_bytes(Key::A, Modifiers::CTRL, TermMode::empty()), Some(vec![0x01]));
    }

    #[test]
    fn plain_letters_are_left_to_text_events() {
        assert_eq!(key_bytes(Key::A, NONE, TermMode::empty()), None);
    }

    #[test]
    fn arrows_follow_application_cursor_mode() {
        assert_eq!(key_bytes(Key::ArrowUp, NONE, TermMode::empty()), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes(Key::ArrowUp, NONE, TermMode::APP_CURSOR), Some(b"\x1bOA".to_vec()));
    }

    #[test]
    fn modified_keys_carry_the_modifier_parameter() {
        assert_eq!(key_bytes(Key::ArrowRight, Modifiers::CTRL, TermMode::empty()), Some(b"\x1b[1;5C".to_vec()));
        assert_eq!(key_bytes(Key::Delete, Modifiers::SHIFT, TermMode::empty()), Some(b"\x1b[3;2~".to_vec()));
    }

    #[test]
    fn alt_prefixes_escape() {
        assert_eq!(key_bytes(Key::Enter, Modifiers::ALT, TermMode::empty()), Some(b"\x1b\r".to_vec()));
    }

    fn action(key: Key, m: Modifiers, has_selection: bool) -> Option<&'static str> {
        clipboard_action(key, m, has_selection).map(|a| match a {
            ClipboardAction::Copy => "copy",
            ClipboardAction::CopyAndClear => "copy and clear",
            ClipboardAction::Paste => "paste",
            ClipboardAction::Ignore => "ignore",
        })
    }

    #[test]
    fn ctrl_c_copies_only_with_a_selection_and_otherwise_interrupts() {
        assert_eq!(action(Key::C, Modifiers::CTRL, true), Some("copy and clear"));
        assert_eq!(action(Key::C, Modifiers::CTRL, false), None);
        assert_eq!(action(Key::C, Modifiers::CTRL | Modifiers::SHIFT, false), Some("copy"));
    }

    #[test]
    fn a_cut_event_is_ctrl_x_for_the_program_unless_the_key_came_too() {
        assert!(cut_is_ctrl_x(Modifiers::CTRL, false));
        assert!(!cut_is_ctrl_x(Modifiers::CTRL, true));
        assert!(!cut_is_ctrl_x(Modifiers::CTRL | Modifiers::SHIFT, false));
        assert!(!cut_is_ctrl_x(NONE, false));
    }

    #[test]
    fn ctrl_v_never_reaches_the_shell_as_a_control_byte() {
        assert_eq!(action(Key::V, Modifiers::CTRL, false), Some("ignore"));
        assert_eq!(action(Key::V, Modifiers::CTRL | Modifiers::SHIFT, false), Some("ignore"));
        assert_eq!(action(Key::Insert, Modifiers::SHIFT, false), Some("paste"));
        assert_eq!(action(Key::V, NONE, false), None);
    }

    #[test]
    fn paste_normalises_newlines_and_brackets_when_enabled() {
        assert_eq!(paste_payload("a\r\nb\nc", false), b"a\rb\rc".to_vec());
        assert_eq!(paste_payload("x\ny", true), b"\x1b[200~x\ry\x1b[201~".to_vec());
    }
}
