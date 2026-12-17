//! Keyboard, paste and mouse input encoded as the bytes a terminal program expects.

use crate::screen::{Modes, MouseMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

impl Mods {
    /// The xterm modifier parameter (1 when none).
    fn param(self) -> u8 {
        1 + u8::from(self.shift)
            + 2 * u8::from(self.alt)
            + 4 * u8::from(self.ctrl)
            + 8 * u8::from(self.meta)
    }

    fn any(self) -> bool {
        self.param() != 1
    }

    fn escape_prefix(self) -> bool {
        self.alt || self.meta
    }
}

pub fn encode_key(key: Key, mods: Mods, modes: &Modes) -> Vec<u8> {
    let plain: Vec<u8> = match key {
        Key::Char(c) => return encode_char(c, mods),
        Key::Enter => vec![b'\r'],
        Key::Tab => vec![b'\t'],
        Key::BackTab => return b"\x1b[Z".to_vec(),
        Key::Backspace => vec![0x7f],
        Key::Escape => vec![0x1b],
        Key::Up => return cursor_key(b'A', mods, modes),
        Key::Down => return cursor_key(b'B', mods, modes),
        Key::Right => return cursor_key(b'C', mods, modes),
        Key::Left => return cursor_key(b'D', mods, modes),
        Key::Home => return cursor_key(b'H', mods, modes),
        Key::End => return cursor_key(b'F', mods, modes),
        Key::PageUp => return tilde_key(5, mods),
        Key::PageDown => return tilde_key(6, mods),
        Key::Insert => return tilde_key(2, mods),
        Key::Delete => return tilde_key(3, mods),
        Key::F(n) => return function_key(n, mods),
    };
    prefixed(plain, mods)
}

fn prefixed(mut bytes: Vec<u8>, mods: Mods) -> Vec<u8> {
    if mods.escape_prefix() {
        bytes.insert(0, 0x1b);
    }
    bytes
}

fn encode_char(c: char, mods: Mods) -> Vec<u8> {
    let mut buf = [0u8; 4];
    let mut bytes = if mods.ctrl {
        match ctrl_byte(c) {
            Some(b) => vec![b],
            None => c.encode_utf8(&mut buf).as_bytes().to_vec(),
        }
    } else {
        c.encode_utf8(&mut buf).as_bytes().to_vec()
    };
    if mods.escape_prefix() {
        bytes.insert(0, 0x1b);
    }
    bytes
}

fn ctrl_byte(c: char) -> Option<u8> {
    match c {
        'a'..='z' => u8::try_from(u32::from(c) - u32::from('a') + 1).ok(),
        'A'..='Z' => u8::try_from(u32::from(c) - u32::from('A') + 1).ok(),
        '@' | ' ' => Some(0),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

fn cursor_key(final_byte: u8, mods: Mods, modes: &Modes) -> Vec<u8> {
    if mods.any() {
        format!("\x1b[1;{}{}", mods.param(), char::from(final_byte)).into_bytes()
    } else if modes.app_cursor {
        vec![0x1b, b'O', final_byte]
    } else {
        vec![0x1b, b'[', final_byte]
    }
}

fn tilde_key(code: u8, mods: Mods) -> Vec<u8> {
    if mods.any() {
        format!("\x1b[{code};{}~", mods.param()).into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    }
}

fn function_key(n: u8, mods: Mods) -> Vec<u8> {
    let final_byte = match n {
        1 => b'P',
        2 => b'Q',
        3 => b'R',
        4 => b'S',
        _ => {
            let code = match n {
                5 => 15,
                6 => 17,
                7 => 18,
                8 => 19,
                9 => 20,
                10 => 21,
                11 => 23,
                12 => 24,
                13 => 25,
                14 => 26,
                15 => 28,
                16 => 29,
                17 => 31,
                18 => 32,
                19 => 33,
                20 => 34,
                _ => return Vec::new(),
            };
            return tilde_key(code, mods);
        }
    };
    if mods.any() {
        format!("\x1b[1;{}{}", mods.param(), char::from(final_byte)).into_bytes()
    } else {
        vec![0x1b, b'O', final_byte]
    }
}

/// Pasted text. A bracketed paste cannot end its own bracket: control characters are dropped.
pub fn encode_paste(text: &str, modes: &Modes) -> Vec<u8> {
    if modes.bracketed_paste {
        // Controls could rebuild the end marker or be read as keystrokes: keep only text.
        let clean: String = text
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))
            .collect();
        format!("\x1b[200~{clean}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Press(MouseButton),
    Release(MouseButton),
    /// Moved with a button held.
    Drag(MouseButton),
    /// Moved with no button held.
    Move,
    WheelUp,
    WheelDown,
}

/// A mouse event at a zero-based cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    pub col: u16,
    pub row: u16,
    pub mods: Mods,
}

fn button_code(b: MouseButton) -> u32 {
    match b {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

/// The report the program asked for, or `None` when it did not ask for this event.
pub fn encode_mouse(ev: MouseEvent, modes: &Modes) -> Option<Vec<u8>> {
    let reported = match ev.kind {
        MouseKind::Move => modes.mouse == MouseMode::Motion,
        MouseKind::Drag(_) => matches!(modes.mouse, MouseMode::Drag | MouseMode::Motion),
        _ => modes.mouse != MouseMode::Off,
    };
    if !reported {
        return None;
    }
    let (mut code, release) = match ev.kind {
        MouseKind::Press(b) => (button_code(b), false),
        MouseKind::Release(b) => (if modes.mouse_sgr { button_code(b) } else { 3 }, true),
        MouseKind::Drag(b) => (button_code(b) + 32, false),
        MouseKind::Move => (3 + 32, false),
        MouseKind::WheelUp => (64, false),
        MouseKind::WheelDown => (65, false),
    };
    code += 4 * u32::from(ev.mods.shift)
        + 8 * u32::from(ev.mods.alt || ev.mods.meta)
        + 16 * u32::from(ev.mods.ctrl);
    let (x, y) = (u32::from(ev.col) + 1, u32::from(ev.row) + 1);
    if modes.mouse_sgr {
        let end = if release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{code};{x};{y}{end}").into_bytes());
    }
    // X10 encoding: one byte per value, offset by 32; cells past 223 do not fit.
    let bytes = [code + 32, x + 32, y + 32].map(u8::try_from);
    match bytes {
        [Ok(c), Ok(x), Ok(y)] => Some(vec![0x1b, b'[', b'M', c, x, y]),
        _ => None,
    }
}
