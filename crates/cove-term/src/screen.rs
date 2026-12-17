//! A terminal screen: `alacritty_terminal` behind a small, owned API.

use std::sync::{Arc, Mutex, MutexGuard};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint};
use alacritty_terminal::term::cell::Cell as RawCell;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, Handler, NamedColor, Processor, Rgb as RawRgb};

pub use alacritty_terminal::term::cell::Flags as CellFlags;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<RawRgb> for Rgb {
    fn from(c: RawRgb) -> Self {
        Rgb {
            r: c.r,
            g: c.g,
            b: c.b,
        }
    }
}

/// One cell as the widget draws it. `INVERSE` is left to the widget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    /// Combining characters that follow `ch`.
    pub extra: Option<String>,
    /// `None`: the terminal's default foreground, which the app draws in its own colours.
    pub fg: Option<Rgb>,
    /// `None`: the terminal's default background; an explicit black is `Some` black.
    pub bg: Option<Rgb>,
    pub flags: CellFlags,
}

/// A position in grid lines: 0 is the top of the live screen, negative lines are scrollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub line: i32,
    pub col: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub point: Point,
    pub visible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseMode {
    #[default]
    Off,
    Click,
    Drag,
    Motion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modes {
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub bracketed_paste: bool,
    pub mouse: MouseMode,
    /// Mouse reports use the SGR encoding.
    pub mouse_sgr: bool,
    pub alt_screen: bool,
}

#[derive(Default)]
struct Shared {
    replies: Vec<u8>,
    title: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) struct Listener(Arc<Mutex<Shared>>);

fn lock(m: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let mut shared = lock(&self.0);
        match event {
            Event::PtyWrite(text) => shared.replies.extend_from_slice(text.as_bytes()),
            Event::Title(t) => shared.title = Some(t),
            Event::ResetTitle => shared.title = None,
            Event::ColorRequest(index, format) => {
                let rgb = palette(index_color(index));
                let reply = format(RawRgb {
                    r: rgb.r,
                    g: rgb.g,
                    b: rgb.b,
                });
                shared.replies.extend_from_slice(reply.as_bytes());
            }
            _ => {}
        }
    }
}

struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

pub struct Screen {
    term: Term<Listener>,
    parser: Processor,
    shared: Arc<Mutex<Shared>>,
    cwd: Option<String>,
    osc7: Osc7Scanner,
    /// A held-back start of a VS16 sequence split across feeds.
    vs16_held: Vec<u8>,
    /// A held-back start of an alternate-screen switch split across feeds.
    alt_held: Vec<u8>,
    /// The main screen as ANSI, taken as the program switched to the alternate screen. The
    /// grids cannot be read back without swapping them, which would disturb the live screen.
    main_on_alt: Option<String>,
    /// The scroll region, which alacritty keeps to itself: a second parser reads the same bytes
    /// and follows only what sets or resets it.
    region: Region,
    region_parser: Processor,
}

impl Screen {
    pub fn new(cols: u16, rows: u16, scrollback: usize) -> Screen {
        let listener = Listener::default();
        let shared = listener.0.clone();
        let config = Config {
            scrolling_history: scrollback,
            ..Config::default()
        };
        let size = size(cols, rows);
        let region = Region::full(size.rows);
        let term = Term::new(config, &size, listener);
        Screen {
            term,
            parser: Processor::new(),
            shared,
            cwd: None,
            osc7: Osc7Scanner::default(),
            vs16_held: Vec::new(),
            alt_held: Vec::new(),
            main_on_alt: None,
            region,
            region_parser: Processor::new(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if let Some(cwd) = self.osc7.scan(bytes) {
            self.cwd = Some(cwd);
        }
        self.region_parser.advance(&mut self.region, bytes);
        // Upstream gives a character followed by VS16 (U+FE0F) one cell; terminals draw it two
        // cells wide. After each VS16, step the cursor over the second cell.
        let mut data = std::mem::take(&mut self.vs16_held);
        data.extend_from_slice(bytes);
        let mut rest = data.as_slice();
        while let Some(at) = find(rest, VS16) {
            let (head, tail) = rest.split_at(at + VS16.len());
            self.advance(head);
            if self.last_char_widens() {
                self.advance(b"\x1b[C");
            }
            rest = tail;
        }
        let held = (1..VS16.len())
            .rev()
            .find(|&n| rest.ends_with(VS16.get(..n).unwrap_or_default()))
            .unwrap_or(0);
        let (body, held) = rest.split_at(rest.len() - held);
        self.advance(body);
        self.vs16_held = held.to_vec();
    }

    /// Parse bytes, noting the main screen as the program switches to the alternate one. Every
    /// `CSI ? params h` that names 1049, 1047 or 47 is fed with the main screen dumped first;
    /// the dump is kept only if the switch happened.
    fn advance(&mut self, bytes: &[u8]) {
        let mut data = std::mem::take(&mut self.alt_held);
        data.extend_from_slice(bytes);
        let mut rest = data.as_slice();
        loop {
            let Some(at) = find(rest, DECSET) else {
                let held = (1..DECSET.len())
                    .rev()
                    .find(|&n| rest.ends_with(DECSET.get(..n).unwrap_or_default()))
                    .unwrap_or(0);
                let (body, held) = rest.split_at(rest.len() - held);
                self.parser.advance(&mut self.term, body);
                self.alt_held = held.to_vec();
                break;
            };
            let (head, csi_on) = rest.split_at(at);
            self.parser.advance(&mut self.term, head);
            let params = csi_on.get(DECSET.len()..).unwrap_or_default();
            let Some(end) = params
                .iter()
                .position(|b| !(b.is_ascii_digit() || *b == b';'))
            else {
                // The sequence is not finished: wait for the rest, unless it is not a real one.
                if csi_on.len() <= MAX_HELD_CSI {
                    self.alt_held = csi_on.to_vec();
                } else {
                    self.parser.advance(&mut self.term, csi_on);
                }
                break;
            };
            let (nums, tail) = params.split_at(end);
            let (final_byte, tail) = tail.split_at(1);
            let csi_len = DECSET.len() + end + 1;
            let csi = csi_on.get(..csi_len).unwrap_or_default();
            let enters = final_byte == b"h" && names_alt_screen(nums);
            let in_alt = self.term.mode().contains(TermMode::ALT_SCREEN);
            let candidate = (enters && !in_alt).then(|| crate::snapshot::dump(self).body);
            self.parser.advance(&mut self.term, csi);
            if candidate.is_some() && self.term.mode().contains(TermMode::ALT_SCREEN) {
                self.main_on_alt = candidate;
            }
            rest = tail;
        }
        if !self.term.mode().contains(TermMode::ALT_SCREEN) {
            self.main_on_alt = None;
        }
    }

    pub(crate) fn main_on_alt(&self) -> Option<&str> {
        self.main_on_alt.as_deref()
    }

    /// Whether the character just written takes a second cell because of its VS16.
    fn last_char_widens(&self) -> bool {
        let grid = self.term.grid();
        let cursor = &grid.cursor;
        if cursor.input_needs_wrap || cursor.point.column.0 == 0 {
            return false;
        }
        let at = GridPoint::new(cursor.point.line, Column(cursor.point.column.0 - 1));
        vs16_widened(&grid[at])
    }

    /// Bytes the program's queries asked for, once. The host writes them to the PTY; the app
    /// drops them.
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut lock(&self.shared).replies)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let size = size(cols, rows);
        // As alacritty does on a resize.
        self.region = Region::full(size.rows);
        self.term.resize(size);
    }

    pub fn modes(&self) -> Modes {
        let m = *self.term.mode();
        Modes {
            app_cursor: m.contains(TermMode::APP_CURSOR),
            app_keypad: m.contains(TermMode::APP_KEYPAD),
            bracketed_paste: m.contains(TermMode::BRACKETED_PASTE),
            mouse: if m.contains(TermMode::MOUSE_MOTION) {
                MouseMode::Motion
            } else if m.contains(TermMode::MOUSE_DRAG) {
                MouseMode::Drag
            } else if m.contains(TermMode::MOUSE_REPORT_CLICK) {
                MouseMode::Click
            } else {
                MouseMode::Off
            },
            mouse_sgr: m.contains(TermMode::SGR_MOUSE),
            alt_screen: m.contains(TermMode::ALT_SCREEN),
        }
    }

    pub fn title(&self) -> Option<String> {
        lock(&self.shared).title.clone()
    }

    /// The directory the shell last reported with OSC 7.
    pub fn cwd(&self) -> Option<String> {
        self.cwd.clone()
    }

    pub fn cells(&self) -> GridView<'_> {
        GridView { screen: self }
    }

    pub fn scroll(&mut self, delta: i32) {
        self.term.scroll_display(Scroll::Delta(delta));
    }

    pub fn selection_text(&self, from: Point, to: Point) -> String {
        self.term.bounds_to_string(grid_point(from), grid_point(to))
    }

    /// The live grid, for the snapshot.
    pub(crate) fn term(&self) -> &Term<Listener> {
        &self.term
    }

    pub(crate) fn cursor_visible(&self) -> bool {
        self.term.mode().contains(TermMode::SHOW_CURSOR)
    }

    /// The scroll region's rows, `top..bottom` (0-based, `bottom` excluded), when it is not the
    /// whole screen.
    pub(crate) fn scroll_region(&self) -> Option<(usize, usize)> {
        let Region { rows, top, bottom } = self.region;
        (top, bottom).ne(&(0, rows)).then_some((top, bottom))
    }

    /// Origin mode (DECOM): cursor positions count from the scroll region's top.
    pub(crate) fn origin_mode(&self) -> bool {
        self.term.mode().contains(TermMode::ORIGIN)
    }
}

/// The scroll region (DECSTBM) as rows `top..bottom` of a screen `rows` high, kept by alacritty's
/// own rules: an empty region is ignored, and a reset or a resize makes it the whole screen.
#[derive(Debug, Clone, Copy)]
struct Region {
    rows: usize,
    top: usize,
    bottom: usize,
}

impl Region {
    fn full(rows: usize) -> Region {
        Region {
            rows,
            top: 0,
            bottom: rows,
        }
    }
}

impl Handler for Region {
    fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>) {
        let bottom = bottom.unwrap_or(self.rows);
        if top >= bottom {
            return;
        }
        self.top = top.saturating_sub(1).min(self.rows);
        self.bottom = bottom.min(self.rows);
    }

    fn reset_state(&mut self) {
        *self = Region::full(self.rows);
    }
}

/// At least 1×1, at most [`crate::bound_size`].
fn size(cols: u16, rows: u16) -> Size {
    let (cols, rows) = crate::bound_size(cols, rows);
    Size {
        cols: usize::from(cols.max(1)),
        rows: usize::from(rows.max(1)),
    }
}

fn grid_point(p: Point) -> GridPoint {
    GridPoint::new(Line(p.line), Column(usize::from(p.col)))
}

/// The visible grid, read cell by cell.
pub struct GridView<'a> {
    screen: &'a Screen,
}

impl GridView<'_> {
    pub fn cols(&self) -> u16 {
        u16::try_from(self.screen.term.columns()).unwrap_or(u16::MAX)
    }

    pub fn rows(&self) -> u16 {
        u16::try_from(self.screen.term.screen_lines()).unwrap_or(u16::MAX)
    }

    /// Lines the viewport is scrolled up into scrollback.
    pub fn display_offset(&self) -> usize {
        self.screen.term.grid().display_offset()
    }

    /// Lines of scrollback above the live screen.
    pub fn history(&self) -> usize {
        self.screen.term.grid().history_size()
    }

    pub fn cursor(&self) -> Cursor {
        let p = self.screen.term.grid().cursor.point;
        Cursor {
            point: Point {
                line: p.line.0,
                col: u16::try_from(p.column.0).unwrap_or(u16::MAX),
            },
            visible: self.screen.cursor_visible(),
        }
    }

    /// The cell at a viewport row and column, `None` outside the grid.
    pub fn cell(&self, row: u16, col: u16) -> Option<Cell> {
        if row >= self.rows() || col >= self.cols() {
            return None;
        }
        let offset = i32::try_from(self.display_offset()).unwrap_or(0);
        let line = Line(i32::from(row) - offset);
        let raw = &self.screen.term.grid()[GridPoint::new(line, Column(usize::from(col)))];
        Some(view_cell(raw))
    }

    pub fn row(&self, row: u16) -> Vec<Cell> {
        (0..self.cols()).filter_map(|c| self.cell(row, c)).collect()
    }
}

const DECSET: &[u8] = b"\x1b[?";
/// A started `CSI ?` longer than this is not held back for its end.
const MAX_HELD_CSI: usize = 64;

/// Whether `;`-separated DECSET numbers include a switch to the alternate screen.
fn names_alt_screen(nums: &[u8]) -> bool {
    nums.split(|&b| b == b';')
        .any(|n| matches!(n, b"1049" | b"1047" | b"47"))
}

const VS16: &[u8] = "\u{fe0f}".as_bytes();

/// A narrow non-ASCII character carrying VS16: drawn two cells wide, so the cell after it is
/// not content.
pub(crate) fn vs16_widened(cell: &RawCell) -> bool {
    !cell.c.is_ascii()
        && !cell.flags.contains(CellFlags::WIDE_CHAR)
        && cell.zerowidth().is_some_and(|z| z.contains(&'\u{fe0f}'))
}

fn view_cell(raw: &RawCell) -> Cell {
    Cell {
        // A tab stores '\t' in the cell where it started; it draws as the blank it is.
        ch: if raw.c == '\t' { ' ' } else { raw.c },
        extra: raw
            .zerowidth()
            .filter(|z| !z.is_empty())
            .map(|z| z.iter().collect()),
        fg: cell_color(raw.fg),
        bg: cell_color(raw.bg),
        flags: raw.flags,
    }
}

const ANSI: [(u8, u8, u8); 16] = [
    (0x00, 0x00, 0x00),
    (0xcd, 0x00, 0x00),
    (0x00, 0xcd, 0x00),
    (0xcd, 0xcd, 0x00),
    (0x00, 0x00, 0xee),
    (0xcd, 0x00, 0xcd),
    (0x00, 0xcd, 0xcd),
    (0xe5, 0xe5, 0xe5),
    (0x7f, 0x7f, 0x7f),
    (0xff, 0x00, 0x00),
    (0x00, 0xff, 0x00),
    (0xff, 0xff, 0x00),
    (0x5c, 0x5c, 0xff),
    (0xff, 0x00, 0xff),
    (0x00, 0xff, 0xff),
    (0xff, 0xff, 0xff),
];
const DEFAULT_FG: Rgb = Rgb {
    r: 0xe5,
    g: 0xe5,
    b: 0xe5,
};
const DEFAULT_BG: Rgb = Rgb {
    r: 0x00,
    g: 0x00,
    b: 0x00,
};

fn rgb((r, g, b): (u8, u8, u8)) -> Rgb {
    Rgb { r, g, b }
}

fn indexed(i: u8) -> Rgb {
    match i {
        0..=15 => ANSI
            .get(usize::from(i))
            .copied()
            .map(rgb)
            .unwrap_or(DEFAULT_FG),
        16..=231 => {
            let n = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
            Rgb {
                r: level(n / 36),
                g: level(n / 6 % 6),
                b: level(n % 6),
            }
        }
        232..=255 => {
            let v = 8 + 10 * (i - 232);
            Rgb { r: v, g: v, b: v }
        }
    }
}

fn palette(color: Color) -> Rgb {
    match color {
        Color::Spec(c) => c.into(),
        Color::Indexed(i) => indexed(i),
        Color::Named(n) => match n {
            NamedColor::Foreground | NamedColor::BrightForeground => DEFAULT_FG,
            NamedColor::Background => DEFAULT_BG,
            other => u8::try_from(other as usize).map_or(DEFAULT_FG, indexed),
        },
    }
}

/// A cell's colour; `None` for the terminal's default foreground or background.
fn cell_color(color: Color) -> Option<Rgb> {
    match color {
        Color::Named(NamedColor::Foreground | NamedColor::Background) => None,
        other => Some(palette(other)),
    }
}

/// The color a `ColorRequest` index names: 0..=255 palette, 256 foreground, 257 background.
fn index_color(index: usize) -> Color {
    match index {
        256 => Color::Named(NamedColor::Foreground),
        257 => Color::Named(NamedColor::Background),
        i => u8::try_from(i).map_or(Color::Named(NamedColor::Foreground), Color::Indexed),
    }
}

/// Finds `ESC ] 7 ; uri (BEL | ESC \)` in the byte stream, across chunk boundaries.
#[derive(Default)]
struct Osc7Scanner {
    pending: Vec<u8>,
}

const OSC7_START: &[u8] = b"\x1b]7;";
const OSC7_MAX: usize = 4096;

impl Osc7Scanner {
    /// The directory of the last complete sequence in `bytes`, if any.
    fn scan(&mut self, bytes: &[u8]) -> Option<String> {
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(bytes);
        let mut found = None;
        let mut from = 0;
        while let Some(rel) = find(data.get(from..)?, OSC7_START) {
            let body = from + rel + OSC7_START.len();
            let rest = data.get(body..)?;
            match rest.iter().position(|&b| b == 0x07 || b == 0x1b) {
                Some(end) => {
                    if let Some(uri) = rest.get(..end) {
                        found = path_of(uri).or(found);
                    }
                    from = body + end;
                }
                None => {
                    if rest.len() < OSC7_MAX {
                        self.pending = data.get(from + rel..)?.to_vec();
                    }
                    return found;
                }
            }
        }
        let tail = data.get(from..).unwrap_or_default();
        let keep = (1..OSC7_START.len())
            .rev()
            .find(|&n| tail.len() >= n && tail.ends_with(OSC7_START.get(..n).unwrap_or_default()))
            .unwrap_or(0);
        self.pending = tail.get(tail.len() - keep..).unwrap_or_default().to_vec();
        found
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// `file://host/path%20x` becomes `/path x`.
fn path_of(uri: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(uri).ok()?.strip_prefix("file://")?;
    let path = text.get(text.find('/')?..)?;
    let mut out = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hi = bytes.next().and_then(|c| char::from(c).to_digit(16));
            let lo = bytes.next().and_then(|c| char::from(c).to_digit(16));
            out.push(u8::try_from(hi? * 16 + lo?).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}
