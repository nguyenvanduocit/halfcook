//! A terminal as an agent uses it: its screen read as lines of text, and text and named keys turned into the bytes a
//! keyboard would send.
use cove_proto::{TerminalCursor, TerminalKey};
use cove_term::{CellFlags, GridView, Key, Modes, Mods, Screen, encode_key};

/// `text` as typed (a `\n` is Enter), then `keys`, encoded for `modes`.
pub(super) fn typed(text: &str, keys: &[TerminalKey], modes: &Modes) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    for c in text.chars() {
        let key = if c == '\n' { Key::Enter } else { Key::Char(c) };
        bytes.extend(encode_key(key, Mods::default(), modes));
    }
    for k in keys {
        let (key, mods) = key_of(*k);
        bytes.extend(encode_key(key, mods, modes));
    }
    bytes
}

fn key_of(k: TerminalKey) -> (Key, Mods) {
    let plain = |key| (key, Mods::default());
    match k {
        TerminalKey::Enter => plain(Key::Enter),
        TerminalKey::Tab => plain(Key::Tab),
        TerminalKey::Esc => plain(Key::Escape),
        TerminalKey::Backspace => plain(Key::Backspace),
        TerminalKey::Up => plain(Key::Up),
        TerminalKey::Down => plain(Key::Down),
        TerminalKey::Left => plain(Key::Left),
        TerminalKey::Right => plain(Key::Right),
        TerminalKey::Home => plain(Key::Home),
        TerminalKey::End => plain(Key::End),
        TerminalKey::PageUp => plain(Key::PageUp),
        TerminalKey::PageDown => plain(Key::PageDown),
        TerminalKey::Delete => plain(Key::Delete),
        TerminalKey::Ctrl(c) => (
            Key::Char(c),
            Mods {
                ctrl: true,
                ..Mods::default()
            },
        ),
        TerminalKey::Alt(c) => (
            Key::Char(c),
            Mods {
                alt: true,
                ..Mods::default()
            },
        ),
    }
}

/// Up to `scrollback` lines of scrollback, then the visible screen, as text with trailing blanks trimmed (lines up to
/// the cursor's stay), and the cursor in those lines. The grid is read through its viewport, scrolled up over the
/// scrollback a screenful at a time and back to where it was.
pub(super) fn lines(screen: &mut Screen, scrollback: usize) -> (Vec<String>, TerminalCursor) {
    let view = screen.cells();
    let (rows, start) = (view.rows(), view.display_offset());
    let above = scrollback.min(view.history());
    let at = view.cursor();
    let cursor_line = usize::try_from(at.point.line)
        .unwrap_or(0)
        .saturating_add(above);
    let cursor = TerminalCursor {
        line: u32::try_from(cursor_line).unwrap_or(u32::MAX),
        col: at.point.col,
        visible: at.visible,
    };
    let total = above.saturating_add(usize::from(rows));
    let mut lines = Vec::with_capacity(total);
    while lines.len() < total {
        // The next line wanted shows on the top row when the viewport is that far up; the live screen's own lines
        // show with it at the bottom.
        let offset = above.saturating_sub(lines.len());
        scroll_to(screen, offset);
        let first = lines.len().saturating_add(offset).saturating_sub(above);
        let view = screen.cells();
        let before = lines.len();
        lines.extend((first..usize::from(rows)).map(|r| row_text(&view, r)));
        if lines.len() == before {
            break;
        }
    }
    scroll_to(screen, start);
    while lines.len() > cursor_line.saturating_add(1) && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    (lines, cursor)
}

fn scroll_to(screen: &mut Screen, offset: usize) {
    let now = screen.cells().display_offset();
    let delta = i64::try_from(offset)
        .unwrap_or(i64::MAX)
        .saturating_sub(i64::try_from(now).unwrap_or(i64::MAX));
    screen.scroll(i32::try_from(delta).unwrap_or(0));
}

/// One viewport row: each character once (a wide one's spacer left out), trailing blanks trimmed.
fn row_text(view: &GridView<'_>, row: usize) -> String {
    let mut text = String::new();
    for cell in view.row(u16::try_from(row).unwrap_or(u16::MAX)) {
        if cell
            .flags
            .intersects(CellFlags::WIDE_CHAR_SPACER | CellFlags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        text.push(cell.ch);
        if let Some(extra) = &cell.extra {
            text.push_str(extra);
        }
    }
    text.truncate(text.trim_end().len());
    text
}
