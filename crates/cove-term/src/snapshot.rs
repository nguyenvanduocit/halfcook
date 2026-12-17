//! A screen as ANSI bytes: scrollback, then the screen, then a preamble that restores modes,
//! cursor and style. Feeding it to a fresh screen of the same size reproduces the grid.

use std::fmt::Write;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point as GridPoint};
use alacritty_terminal::term::cell::{Cell as RawCell, Flags};
use alacritty_terminal::vte::ansi::{Color, NamedColor};

use crate::screen::{MouseMode, Screen, vs16_widened};

/// The visible grid as ANSI, with the cursor's style and position.
pub(crate) struct Dump {
    /// Scrollback, screen, then the cursor position.
    pub(crate) body: String,
    /// The style the next character is written in.
    template: Style,
}

pub(crate) fn dump(screen: &Screen) -> Dump {
    let grid = screen.term().grid();
    let mut out = String::from("\x1b[0m\x1b[H");
    let top = grid.topmost_line().0;
    let bottom = grid.bottommost_line().0;
    let cols = grid.columns();
    let mut style = Style::default();
    for line in top..=bottom {
        let cell_at = |c: usize| (c < cols).then(|| &grid[GridPoint::new(Line(line), Column(c))]);
        let wraps =
            cols > 0 && cell_at(cols - 1).is_some_and(|c| c.flags.contains(Flags::WRAPLINE));
        let used = if wraps {
            cols
        } else {
            used_columns(cols, &cell_at)
        };
        let mut skip_next = false;
        for c in 0..used {
            let Some(cell) = cell_at(c) else { continue };
            if std::mem::take(&mut skip_next) || cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            skip_next = vs16_widened(cell);
            style.switch_to(Style::of(cell), &mut out);
            // A tab stores '\t' in the cell where it started; replayed, it would jump to the next
            // tab stop instead of painting this one cell.
            out.push(if cell.c == '\t' || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                ' '
            } else {
                cell.c
            });
            if let Some(z) = cell.zerowidth() {
                out.extend(z);
            }
        }
        if line < bottom && !wraps {
            style.switch_to(Style::default(), &mut out);
            out.push_str("\r\n");
        }
    }

    style.switch_to(Style::default(), &mut out);
    let cursor = grid.cursor.point;
    let _ = write!(out, "\x1b[{};{}H", cursor.line.0 + 1, cursor.column.0 + 1);
    Dump {
        body: out,
        template: Style::of(&grid.cursor.template),
    }
}

/// A screen as ANSI. Reads the screen and leaves it as it was.
pub fn snapshot(screen: &Screen) -> Vec<u8> {
    let modes = screen.modes();
    let active = dump(screen);
    let mut out = String::from("\x1b[0m\x1b[H\x1b[2J");
    if modes.alt_screen {
        // The main screen is the one saved as the program switched away from it.
        out.push_str(screen.main_on_alt().unwrap_or_default());
        out.push_str("\x1b[?1049h\x1b[0m\x1b[H\x1b[2J");
    }
    out.push_str(&active.body);

    // Preamble: style of the next character, modes, title, directory, cursor.
    active.template.write(&mut out);
    let flag = |on: bool, code: &str| {
        if on {
            format!("\x1b[?{code}h")
        } else {
            String::new()
        }
    };
    out.push_str(&flag(modes.app_cursor, "1"));
    if modes.app_keypad {
        out.push_str("\x1b=");
    }
    out.push_str(&flag(modes.bracketed_paste, "2004"));
    out.push_str(&flag(
        modes.mouse != MouseMode::Off,
        match modes.mouse {
            MouseMode::Motion => "1003",
            MouseMode::Drag => "1002",
            _ => "1000",
        },
    ));
    out.push_str(&flag(modes.mouse_sgr, "1006"));
    if !screen.cursor_visible() {
        out.push_str("\x1b[?25l");
    }
    if let Some(title) = screen.title() {
        let _ = write!(out, "\x1b]0;{}\x07", strip_controls(&title));
    }
    if let Some(cwd) = screen.cwd() {
        let _ = write!(out, "\x1b]7;file://{}\x07", percent_encode(&cwd));
    }
    scroll_region(screen, &mut out);
    out.into_bytes()
}

/// The scroll region and origin mode, last: each homes the cursor, so it goes back where it was,
/// counted from the region's top under origin mode.
fn scroll_region(screen: &Screen, out: &mut String) {
    let region = screen.scroll_region();
    let origin = screen.origin_mode();
    if region.is_none() && !origin {
        return;
    }
    let mut top = 0;
    if let Some((t, bottom)) = region {
        let _ = write!(out, "\x1b[{};{bottom}r", t + 1);
        top = t;
    }
    let cursor = screen.term().grid().cursor.point;
    let mut line = usize::try_from(cursor.line.0).unwrap_or(0);
    if origin {
        out.push_str("\x1b[?6h");
        line = line.saturating_sub(top);
    }
    let _ = write!(out, "\x1b[{};{}H", line + 1, cursor.column.0 + 1);
}

/// Columns up to the last one that is not a plain blank.
fn used_columns<'a>(cols: usize, cell_at: &impl Fn(usize) -> Option<&'a RawCell>) -> usize {
    (0..cols)
        .rev()
        .find(|&c| cell_at(c).is_some_and(|cell| !is_plain_blank(cell)))
        .map_or(0, |c| c + 1)
}

fn is_plain_blank(c: &RawCell) -> bool {
    c.c == ' '
        && c.fg == Color::Named(NamedColor::Foreground)
        && c.bg == Color::Named(NamedColor::Background)
        && c.flags.difference(Flags::WRAPLINE).is_empty()
        && c.zerowidth().is_none_or(<[char]>::is_empty)
}

fn strip_controls(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

fn percent_encode(path: &str) -> String {
    let mut out = String::new();
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Style {
    fg: Color,
    bg: Color,
    flags: Flags,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            fg: Color::Named(NamedColor::Foreground),
            bg: Color::Named(NamedColor::Background),
            flags: Flags::empty(),
        }
    }
}

impl Style {
    fn of(cell: &RawCell) -> Style {
        let keep = Flags::INVERSE
            | Flags::BOLD
            | Flags::ITALIC
            | Flags::DIM
            | Flags::HIDDEN
            | Flags::STRIKEOUT
            | Flags::ALL_UNDERLINES;
        Style {
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags.intersection(keep),
        }
    }

    /// Emit the SGR that turns `self` into `next`.
    fn switch_to(&mut self, next: Style, out: &mut String) {
        if *self != next {
            next.write(out);
            *self = next;
        }
    }

    fn write(&self, out: &mut String) {
        out.push_str("\x1b[0");
        let f = self.flags;
        for (flag, code) in [
            (Flags::BOLD, "1"),
            (Flags::DIM, "2"),
            (Flags::ITALIC, "3"),
            (Flags::UNDERLINE, "4"),
            (Flags::DOUBLE_UNDERLINE, "21"),
            (Flags::UNDERCURL, "4:3"),
            (Flags::DOTTED_UNDERLINE, "4:4"),
            (Flags::DASHED_UNDERLINE, "4:5"),
            (Flags::INVERSE, "7"),
            (Flags::HIDDEN, "8"),
            (Flags::STRIKEOUT, "9"),
        ] {
            if f.contains(flag) {
                out.push(';');
                out.push_str(code);
            }
        }
        color(self.fg, 30, 38, out);
        color(self.bg, 40, 48, out);
        out.push('m');
    }
}

/// `base` is 30 for foreground, 40 for background; `ext` is 38 or 48.
fn color(c: Color, base: u8, ext: u8, out: &mut String) {
    let _ = match c {
        Color::Named(n) => match n as usize {
            i @ 0..=7 => write!(out, ";{}", usize::from(base) + i),
            i @ 8..=15 => write!(out, ";{}", usize::from(base) + 60 + i - 8),
            _ => Ok(()),
        },
        Color::Indexed(i) => write!(out, ";{ext};5;{i}"),
        Color::Spec(c) => write!(out, ";{ext};2;{};{};{}", c.r, c.g, c.b),
    };
}
