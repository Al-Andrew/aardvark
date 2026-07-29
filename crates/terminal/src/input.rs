use crate::state::GridSnapshot;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    Function(u8),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
}

pub fn encode_key(key: Key, modifiers: Modifiers, state: &GridSnapshot) -> Vec<u8> {
    if let Key::Char(character) = key {
        let mut output = Vec::new();
        if modifiers.alt {
            output.push(0x1b);
        }
        if modifiers.control
            && let Some(control) = control_character(character)
        {
            output.push(control);
            return output;
        }
        let mut encoded = [0; 4];
        output.extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
        return output;
    }

    let modifier_code = 1
        + u8::from(modifiers.shift)
        + 2 * u8::from(modifiers.alt)
        + 4 * u8::from(modifiers.control);
    if modifier_code > 1
        && let Some(sequence) = modified_key_sequence(key, modifier_code)
    {
        return sequence.into_bytes();
    }

    let sequence: &[u8] = match key {
        Key::Enter => b"\r",
        Key::Tab => b"\t",
        Key::BackTab => b"\x1b[Z",
        Key::Backspace => b"\x7f",
        Key::Escape => b"\x1b",
        Key::Up if state.application_cursor => b"\x1bOA",
        Key::Down if state.application_cursor => b"\x1bOB",
        Key::Right if state.application_cursor => b"\x1bOC",
        Key::Left if state.application_cursor => b"\x1bOD",
        Key::Up => b"\x1b[A",
        Key::Down => b"\x1b[B",
        Key::Right => b"\x1b[C",
        Key::Left => b"\x1b[D",
        Key::Home => b"\x1b[H",
        Key::End => b"\x1b[F",
        Key::Insert => b"\x1b[2~",
        Key::Delete => b"\x1b[3~",
        Key::PageUp => b"\x1b[5~",
        Key::PageDown => b"\x1b[6~",
        Key::Function(1) => b"\x1bOP",
        Key::Function(2) => b"\x1bOQ",
        Key::Function(3) => b"\x1bOR",
        Key::Function(4) => b"\x1bOS",
        Key::Function(5) => b"\x1b[15~",
        Key::Function(6) => b"\x1b[17~",
        Key::Function(7) => b"\x1b[18~",
        Key::Function(8) => b"\x1b[19~",
        Key::Function(9) => b"\x1b[20~",
        Key::Function(10) => b"\x1b[21~",
        Key::Function(11) => b"\x1b[23~",
        Key::Function(12) => b"\x1b[24~",
        Key::Function(_) | Key::Char(_) => return Vec::new(),
    };
    let mut output = Vec::with_capacity(sequence.len() + usize::from(modifiers.alt));
    if modifiers.alt {
        output.push(0x1b);
    }
    output.extend_from_slice(sequence);
    output
}

fn modified_key_sequence(key: Key, modifier: u8) -> Option<String> {
    let sequence = match key {
        Key::Up => format!("\x1b[1;{modifier}A"),
        Key::Down => format!("\x1b[1;{modifier}B"),
        Key::Right => format!("\x1b[1;{modifier}C"),
        Key::Left => format!("\x1b[1;{modifier}D"),
        Key::Home => format!("\x1b[1;{modifier}H"),
        Key::End => format!("\x1b[1;{modifier}F"),
        Key::Insert => format!("\x1b[2;{modifier}~"),
        Key::Delete => format!("\x1b[3;{modifier}~"),
        Key::PageUp => format!("\x1b[5;{modifier}~"),
        Key::PageDown => format!("\x1b[6;{modifier}~"),
        Key::Function(number @ 1..=4) => {
            let final_byte = char::from(b'P' + number - 1);
            format!("\x1b[1;{modifier}{final_byte}")
        }
        Key::Function(number @ 5..=12) => {
            let code = [15, 17, 18, 19, 20, 21, 23, 24][usize::from(number - 5)];
            format!("\x1b[{code};{modifier}~")
        }
        _ => return None,
    };
    Some(sequence)
}

fn control_character(character: char) -> Option<u8> {
    match character {
        '@' | ' ' => Some(0),
        'a'..='z' => Some(character as u8 - b'a' + 1),
        'A'..='Z' => Some(character as u8 - b'A' + 1),
        '[' => Some(27),
        '\\' => Some(28),
        ']' => Some(29),
        '^' => Some(30),
        '_' => Some(31),
        '?' => Some(127),
        _ => None,
    }
}

pub fn encode_paste(text: &str, state: &GridSnapshot) -> Vec<u8> {
    if state.bracketed_paste {
        let sanitized = text.replace("\x1b[201~", "");
        format!("\x1b[200~{sanitized}\x1b[201~").into_bytes()
    } else {
        text.as_bytes().to_vec()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseKind {
    Press,
    Release,
    Drag,
    Move,
}

pub fn encode_mouse(
    kind: MouseKind,
    button: Option<MouseButton>,
    modifiers: Modifiers,
    column: u16,
    row: u16,
    state: &GridSnapshot,
) -> Vec<u8> {
    use crate::state::MouseProtocol;
    if state.mouse_protocol == MouseProtocol::None
        && state.alternate_screen
        && state.alternate_scroll
    {
        return match button {
            Some(MouseButton::WheelUp) if kind == MouseKind::Press => b"\x1b[A".to_vec(),
            Some(MouseButton::WheelDown) if kind == MouseKind::Press => b"\x1b[B".to_vec(),
            _ => Vec::new(),
        };
    }
    if state.mouse_protocol == MouseProtocol::None
        || state.mouse_protocol == MouseProtocol::X10 && kind != MouseKind::Press
        || state.mouse_protocol == MouseProtocol::Normal
            && matches!(kind, MouseKind::Drag | MouseKind::Move)
        || state.mouse_protocol == MouseProtocol::ButtonMotion
            && (kind == MouseKind::Move || button.is_none())
    {
        return Vec::new();
    }
    let mut code = match button {
        Some(MouseButton::Left) => 0,
        Some(MouseButton::Middle) => 1,
        Some(MouseButton::Right) => 2,
        Some(MouseButton::WheelUp) => 64,
        Some(MouseButton::WheelDown) => 65,
        None => 3,
    };
    code |= (4 * u8::from(modifiers.shift))
        | (8 * u8::from(modifiers.alt))
        | (16 * u8::from(modifiers.control));
    if matches!(kind, MouseKind::Drag | MouseKind::Move) {
        code |= 32;
    }
    if state.sgr_mouse {
        let suffix = if kind == MouseKind::Release { 'm' } else { 'M' };
        format!(
            "\x1b[<{code};{};{}{suffix}",
            column.saturating_add(1),
            row.saturating_add(1)
        )
        .into_bytes()
    } else if state.utf8_mouse {
        if column > 2014 || row > 2014 {
            return Vec::new();
        }
        let mut bytes = vec![
            0x1b,
            b'[',
            b'M',
            32 + if kind == MouseKind::Release { 3 } else { code },
        ];
        for coordinate in [column, row] {
            let mut encoded = [0; 4];
            bytes.extend_from_slice(
                char::from_u32(u32::from(coordinate) + 33)
                    .expect("bounded mouse coordinate is a scalar")
                    .encode_utf8(&mut encoded)
                    .as_bytes(),
            );
        }
        bytes
    } else {
        if column > 222 || row > 222 {
            return Vec::new();
        }
        vec![
            0x1b,
            b'[',
            b'M',
            32 + if kind == MouseKind::Release { 3 } else { code },
            column as u8 + 33,
            row as u8 + 33,
        ]
    }
}

#[cfg(test)]
mod tests {
    use crate::state::{CellAttributes, GridCursor, GridSize, MouseProtocol, TerminalColor};

    use super::*;

    fn state() -> GridSnapshot {
        GridSnapshot {
            size: GridSize::new(80, 24),
            cells: Vec::new(),
            cursor: GridCursor {
                column: 0,
                row: 0,
                visible: true,
                shape: crate::state::CursorShape::Block,
                blinking: false,
                color: TerminalColor::DefaultCursor,
            },
            alternate_screen: false,
            bracketed_paste: false,
            mouse_protocol: MouseProtocol::None,
            sgr_mouse: false,
            utf8_mouse: false,
            focus_reporting: false,
            application_cursor: false,
            alternate_scroll: false,
        }
    }

    #[test]
    fn key_encoding_honors_application_cursor_and_utf8_control_modifiers() {
        let mut terminal = state();
        terminal.application_cursor = true;
        assert_eq!(
            encode_key(Key::Up, Modifiers::default(), &terminal),
            b"\x1bOA"
        );
        assert_eq!(
            encode_key(Key::Char('界'), Modifiers::default(), &terminal),
            "界".as_bytes()
        );
        assert_eq!(
            encode_key(
                Key::Char('c'),
                Modifiers {
                    control: true,
                    ..Modifiers::default()
                },
                &terminal
            ),
            b"\x03"
        );
    }

    #[test]
    fn paste_and_mouse_encoding_follow_child_modes() {
        let mut terminal = state();
        terminal.bracketed_paste = true;
        terminal.mouse_protocol = MouseProtocol::Normal;
        terminal.sgr_mouse = true;
        assert_eq!(encode_paste("hello", &terminal), b"\x1b[200~hello\x1b[201~");
        assert_eq!(
            encode_mouse(
                MouseKind::Press,
                Some(MouseButton::Left),
                Modifiers::default(),
                2,
                3,
                &terminal
            ),
            b"\x1b[<0;3;4M"
        );
    }

    #[test]
    fn alternate_scroll_translates_wheel_events_without_mouse_reporting() {
        let mut terminal = state();
        terminal.alternate_screen = true;
        terminal.alternate_scroll = true;

        assert_eq!(
            encode_mouse(
                MouseKind::Press,
                Some(MouseButton::WheelUp),
                Modifiers::default(),
                2,
                3,
                &terminal
            ),
            b"\x1b[A"
        );
        assert_eq!(
            encode_mouse(
                MouseKind::Press,
                Some(MouseButton::WheelDown),
                Modifiers::default(),
                2,
                3,
                &terminal
            ),
            b"\x1b[B"
        );
    }

    #[test]
    fn public_snapshot_types_do_not_expose_emulator_types() {
        let _ = (CellAttributes::default(), TerminalColor::DefaultForeground);
    }
}
