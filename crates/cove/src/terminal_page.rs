//! A terminal on the host, opened from a project in the sidebar and shown in the main area: its title row, the grid
//! fed by the host's frames, the right-hand bar with Details, Processes and Ports, and on a phone a key bar under it.
//!
//! The page keeps its own emulator (`cove_term::Screen`), fed by the host's snapshot then its output; the host answers
//! every terminal query, so the emulator's replies are dropped here. Leaving the page detaches; coming back shows the
//! grid as it was left while the host's fresh snapshot arrives.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use cove_proto::{PortInfo, Project, ProjectId, Request, SessionProcesses, TerminalId, TerminalInfo, TerminalStatus};
use cove_term::{CellFlags, Frame, Key as TKey, Mods, MouseButton, MouseEvent, MouseKind as TMouse, Point, Screen};
use gui::component::{dynamic_view, show};
use gui::grid::{
    CellText, Cursor as GridCursor, CursorShape, GridCell, GridModel, GridMouse, GridPoint, GridScroll, MouseKind,
    Underline, grid,
};
use gui::prelude::*;
use gui::{Color, Div, Element, FocusHandle, FontFamily, Icon, Key, KeyEvent, NamedKey, PointerButton, PointerKind, Signal, div, icon, text, text_bound};
use shadcn::{
    ButtonSize, ButtonVariant, MenuItem, button, context_menu, context_menu_content, context_menu_item,
    context_menu_trigger, theme, tooltip,
};

use crate::app::{App, HostView, PAGE_GREY, State, column, fail, host_label, request, row, send, title_row_height};
use crate::net::Cmd;
use crate::present;

/// A terminal, as the app names it: its host's key and its id.
pub(crate) type TermKey = (String, TerminalId);

/// Lines of scrollback the page's emulator keeps, as the host's does.
const SCROLLBACK: usize = 10_000;
/// The size a terminal opens at before any terminal page has measured its grid.
const FIRST_SIZE: (u16, u16) = (80, 24);
/// The grid's font size on a wide window and on a phone.
const FONT_SIZE: f32 = 13.0;
const PHONE_FONT_SIZE: f32 = 12.0;
/// The light green of a running terminal's glyph.
const RUNNING: u32 = 0x4ade80;
/// How often the Processes and Ports tabs ask the host again while they show.
const POLL: Duration = Duration::from_secs(2);

/// What the terminal's side panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TermTab {
    Details,
    Processes,
    Ports,
}

/// The tabs in the bar's order: tab, icon, devtools name, label.
const TABS: [(TermTab, Icon, &str, &str); 3] = [
    (TermTab::Details, Icon::Info, "term-details", "Details"),
    (TermTab::Processes, Icon::Activity, "term-processes", "Processes"),
    (TermTab::Ports, Icon::Globe, "term-ports", "Ports"),
];

/// A port of a terminal's host reachable on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Forward {
    pub(crate) host: String,
    pub(crate) terminal: TerminalId,
    /// The port on the host.
    pub(crate) port: u16,
    /// The port on this machine.
    pub(crate) local: u16,
}

/// The open terminal and everything about showing it.
#[derive(Clone)]
pub(crate) struct Terminal {
    /// The terminal the page shows; `None`: the page shows a session or the start page.
    pub(crate) open: Signal<Option<TermKey>>,
    /// What the grid draws.
    model: Signal<GridModel>,
    /// The side panel's view; `None`: closed (on a phone, the terminal shows).
    side: Signal<Option<TermTab>>,
    processes: Signal<Option<Result<SessionProcesses, String>>>,
    ports: Signal<Option<Result<Vec<PortInfo>, String>>>,
    /// Every forwarded port, of any terminal.
    pub(crate) forwards: Signal<Vec<Forward>>,
    /// The shell exited while the page showed it.
    exited: Signal<bool>,
    /// The key bar's ctrl is latched for the next key.
    ctrl: Signal<bool>,
    /// The title and folder the shell last reported, live.
    title: Signal<Option<String>>,
    folder: Signal<Option<String>>,
    /// The grid's size in cells.
    size: Signal<(u16, u16)>,
    focus: FocusHandle,
    core: Rc<RefCell<Core>>,
}

/// What is not drawn: the emulator, and the grids of terminals left.
#[derive(Default)]
struct Core {
    /// The emulator, once the first snapshot arrived.
    screen: Option<Screen>,
    /// The emulator a snapshot is being read into.
    pending: Option<Screen>,
    /// A link was asked for the open terminal.
    attached: bool,
    /// A redraw is scheduled.
    dirty: bool,
    /// The selection in screen lines (negative: scrollback), from where the press went down.
    selection: Option<(Point, Point)>,
    /// The size the last grid measured, for the next terminal to open at.
    last_size: Option<(u16, u16)>,
    /// The grid each terminal showed when it was left, by host and id.
    seen: HashMap<(String, String), GridModel>,
}

impl Terminal {
    pub(crate) fn new() -> Terminal {
        let (cols, rows) = FIRST_SIZE;
        Terminal {
            open: Signal::new(None),
            model: Signal::new(GridModel::new(cols, rows)),
            side: Signal::new(None),
            processes: Signal::new(None),
            ports: Signal::new(None),
            forwards: Signal::new(Vec::new()),
            exited: Signal::new(false),
            ctrl: Signal::new(false),
            title: Signal::new(None),
            folder: Signal::new(None),
            size: Signal::new((0, 0)),
            focus: FocusHandle::new(),
            core: Rc::default(),
        }
    }
}

// ── opening, leaving, frames ─────────────────────────────────────────────────

/// Starts a terminal in `project` of `host` at the size the last grid measured; it opens once the host made it.
pub(crate) fn new_terminal(app: &App, host: String, project: ProjectId) {
    let (cols, rows) = app.term.core.borrow().last_size.unwrap_or(FIRST_SIZE);
    send(app, Cmd::OpenTerminal { host, project, cols, rows });
}

/// Shows terminal `terminal` of `host` in the main area, in place of the session or terminal shown.
pub(crate) fn open_terminal(app: &App, host: String, terminal: TerminalId) {
    let (s, t) = (app.s, &app.term);
    gui::batch(|| {
        s.settings_open.set(false);
        s.list_open.set(false);
    });
    let key = (host, terminal);
    if t.open.with_untracked(|o| o.as_ref() == Some(&key)) {
        return;
    }
    leave(app);
    let cached = t.core.borrow_mut().seen.remove(&(key.0.clone(), key.1.0.clone()));
    let size = t.size.get_untracked();
    gui::batch(|| {
        t.model.set(cached.unwrap_or_else(|| GridModel::new(size.0.max(1), size.1.max(1))));
        t.processes.set(None);
        t.ports.set(None);
        t.exited.set(false);
        t.ctrl.set(false);
        t.title.set(None);
        t.folder.set(None);
        t.open.set(Some(key));
    });
    // A grid already measured gives the size to attach at; otherwise its first measure attaches.
    if size.0 > 0 && size.1 > 0 {
        attach(app, size);
    }
}

/// The page stops showing its terminal (a session opens, or the terminal closes): its link ends, and its grid is
/// kept for when it opens again.
pub(crate) fn leave(app: &App) {
    let t = &app.term;
    let Some((host, terminal)) = t.open.get_untracked() else {
        return;
    };
    {
        let mut core = t.core.borrow_mut();
        core.screen = None;
        core.pending = None;
        core.attached = false;
        core.selection = None;
        core.seen.insert((host.clone(), terminal.0.clone()), t.model.get_untracked());
    }
    t.open.set(None);
    send(app, Cmd::DetachTerminal { host, terminal });
}

/// Asks for the open terminal's link at `size`.
fn attach(app: &App, (cols, rows): (u16, u16)) {
    let t = &app.term;
    let Some((host, terminal)) = t.open.get_untracked() else {
        return;
    };
    t.core.borrow_mut().attached = true;
    send(app, Cmd::AttachTerminal { host, terminal, cols, rows });
}

/// The grid fits `cols` × `rows`: attach at that size, or resize the terminal on the host and here.
fn sized(app: &App, cols: u16, rows: u16) {
    let t = &app.term;
    if cols == 0 || rows == 0 {
        return;
    }
    t.size.set((cols, rows));
    let attached = {
        let mut core = t.core.borrow_mut();
        core.last_size = Some((cols, rows));
        if let Some(screen) = core.screen.as_mut() {
            screen.resize(cols, rows);
        }
        core.attached
    };
    if !attached {
        attach(app, (cols, rows));
        return;
    }
    if let Some((host, terminal)) = t.open.get_untracked() {
        send(app, Cmd::ResizeTerminal { host, terminal, cols, rows });
    }
    redraw(t);
}

/// A frame of terminal `terminal` of `host` arrived.
pub(crate) fn on_frame(app: &App, host: &str, terminal: &TerminalId, frame: Frame) {
    let t = &app.term;
    if !t.open.with_untracked(|o| o.as_ref().is_some_and(|(h, id)| h == host && id == terminal)) {
        return;
    }
    let mut core = t.core.borrow_mut();
    match frame {
        Frame::SnapshotBegin { cols, rows, .. } => core.pending = Some(Screen::new(cols, rows, SCROLLBACK)),
        Frame::SnapshotChunk(bytes) => {
            if let Some(s) = core.pending.as_mut() {
                s.feed(&bytes);
                let _ = s.take_replies();
            }
        }
        Frame::SnapshotEnd => {
            if let Some(mut s) = core.pending.take() {
                // The grid may have been measured at another size since the attach asked.
                if let Some((cols, rows)) = core.last_size.filter(|_| t.size.get_untracked().0 > 0) {
                    s.resize(cols, rows);
                }
                core.screen = Some(s);
                core.selection = None;
            }
        }
        Frame::Output { bytes, .. } => {
            if let Some(s) = core.screen.as_mut() {
                s.feed(&bytes);
                let _ = s.take_replies();
            }
        }
        Frame::Exit { .. } => t.exited.set(true),
        Frame::Input(_) => return,
    }
    // Draw once for all the frames that arrive together.
    if core.screen.is_some() && !core.dirty {
        core.dirty = true;
        let t = t.clone();
        gui::clock::after(Duration::ZERO, move || redraw(&t));
    }
}

/// The host no longer has the terminal: the page leaves it.
pub(crate) fn gone(app: &App, host: &str, terminal: &TerminalId) {
    if app.term.open.with_untracked(|o| o.as_ref().is_some_and(|(h, id)| h == host && id == terminal)) {
        leave(app);
    }
}

/// Closes terminal `key` on its host; the page leaves it now, its row goes once the host lists it gone.
pub(crate) fn close_terminal(app: &App, key: TermKey) {
    if app.term.open.with_untracked(|o| o.as_ref() == Some(&key)) {
        leave(app);
    }
    let (host, terminal) = key;
    app.term.forwards.update(|f| f.retain(|x| !(x.host == host && x.terminal == terminal)));
    request(app, host, Request::CloseTerminal { terminal });
}

/// The host listens for `port` here now, on `local`: open it in the browser.
pub(crate) fn forwarding(app: &App, host: String, terminal: TerminalId, port: u16, local: Result<u16, String>) {
    match local {
        Ok(local) => {
            app.term.forwards.update(|f| {
                f.retain(|x| !(x.host == host && x.terminal == terminal && x.port == port));
                f.push(Forward { host, terminal, port, local });
            });
            crate::app::open_url(&format!("http://localhost:{local}"));
        }
        Err(e) => fail(format!("Could not forward port {port}: {e}")),
    }
}

/// The emulator's screen into the grid's model: only rows whose cells changed are drawn again.
fn redraw(t: &Terminal) {
    let mut core = t.core.borrow_mut();
    core.dirty = false;
    let selection = core.selection;
    let Some(screen) = core.screen.as_ref() else {
        return;
    };
    let view = screen.cells();
    let (cols, rows) = (view.cols(), view.rows());
    let offset = i32::try_from(view.display_offset()).unwrap_or(0);
    let history = u32::try_from(view.history()).unwrap_or(u32::MAX);
    let cursor = view.cursor();
    let cursor_row = cursor.point.line.saturating_add(offset);
    let cells: Vec<Vec<GridCell>> = (0..rows).map(|y| view.row(y).iter().map(grid_cell).collect()).collect();
    let shown_selection = selection.and_then(|(a, b)| shown(a, b, offset, rows));
    let (title, folder) = (screen.title().filter(|x| !x.is_empty()), screen.cwd());
    drop(core);
    t.model.update(|m| {
        if (m.cols(), m.rows()) != (cols, rows) {
            m.resize(cols, rows);
        }
        for (y, row) in (0_u16..).zip(&cells) {
            m.set_row(y, row);
        }
        m.set_cursor(GridCursor {
            point: GridPoint::new(cursor.point.col, u16::try_from(cursor_row).unwrap_or(0)),
            shape: CursorShape::Block,
            color: Color::hex(0xe5e5e5),
            visible: cursor.visible && (0..i32::from(rows)).contains(&cursor_row),
            blinking: false,
        });
        m.set_selection(shown_selection);
        m.set_scrollback(u32::try_from(offset).unwrap_or(0), history);
    });
    if t.title.with_untracked(|x| *x != title) {
        t.title.set(title);
    }
    if folder.is_some() && t.folder.with_untracked(|x| *x != folder) {
        t.folder.set(folder);
    }
}

/// The part of a selection from `a` to `b` (screen lines) the viewport shows, scrolled back `offset` lines.
fn shown(a: Point, b: Point, offset: i32, rows: u16) -> Option<(GridPoint, GridPoint)> {
    let (from, to) = if (a.line, a.col) <= (b.line, b.col) { (a, b) } else { (b, a) };
    let (top, bottom) = (from.line.saturating_add(offset), to.line.saturating_add(offset));
    let last = i32::from(rows).saturating_sub(1);
    if bottom < 0 || top > last {
        return None;
    }
    let at = |line: i32, col: u16| GridPoint::new(col, u16::try_from(line).unwrap_or(0));
    let start = if top < 0 { at(0, 0) } else { at(top, from.col) };
    let end = if bottom > last { at(last, u16::MAX) } else { at(bottom, to.col) };
    Some((start, end))
}

/// The page's grey stands for the terminal's default black, so the grid sits on the page as the chat does.
fn color(c: cove_term::Rgb) -> Color {
    if (c.r, c.g, c.b) == (0, 0, 0) {
        Color::hex(PAGE_GREY)
    } else {
        Color::hex(u32::from(c.r) << 16 | u32::from(c.g) << 8 | u32::from(c.b))
    }
}

/// One emulator cell as the grid draws it.
fn grid_cell(c: &cove_term::Cell) -> GridCell {
    let f = c.flags;
    let spacer = f.intersects(CellFlags::WIDE_CHAR_SPACER | CellFlags::LEADING_WIDE_CHAR_SPACER);
    let text = if spacer || f.contains(CellFlags::HIDDEN) {
        CellText::BLANK
    } else {
        CellText::with_combining(c.ch, c.extra.as_deref().unwrap_or(""))
    };
    let (mut fg, mut bg) = (color(c.fg), color(c.bg));
    if f.contains(CellFlags::DIM) {
        fg = fg.opacity(0.6);
    }
    // Swapped here: the page's grey must stay the text colour of an inverse cell on the default background.
    if f.contains(CellFlags::INVERSE) {
        std::mem::swap(&mut fg, &mut bg);
    }
    let underline = if f.contains(CellFlags::UNDERCURL) {
        Underline::Curly
    } else if f.contains(CellFlags::DOUBLE_UNDERLINE) {
        Underline::Double
    } else if f.contains(CellFlags::DOTTED_UNDERLINE) {
        Underline::Dotted
    } else if f.contains(CellFlags::DASHED_UNDERLINE) {
        Underline::Dashed
    } else if f.contains(CellFlags::UNDERLINE) {
        Underline::Single
    } else {
        Underline::None
    };
    GridCell {
        text,
        fg,
        bg,
        bold: f.contains(CellFlags::BOLD),
        italic: f.contains(CellFlags::ITALIC),
        underline,
        strike: f.contains(CellFlags::STRIKEOUT),
        inverse: false,
        wide: f.contains(CellFlags::WIDE_CHAR),
    }
}

// ── input ────────────────────────────────────────────────────────────────────

/// The terminal shown has ended: its rows are grey, and what is typed goes nowhere.
fn ended(app: &App) -> bool {
    app.term.exited.get_untracked()
        || open_info(app.s, &app.term, false).is_some_and(|(x, _)| matches!(x.status, TerminalStatus::Exited { .. }))
}

/// Sends `bytes` to the open terminal's program, the view back at the live screen; nothing once it ended.
fn type_bytes(app: &App, bytes: Vec<u8>) {
    let t = &app.term;
    if bytes.is_empty() || ended(app) {
        return;
    }
    let Some((host, terminal)) = t.open.get_untracked() else {
        return;
    };
    let back = {
        let mut core = t.core.borrow_mut();
        core.screen.as_mut().is_some_and(|s| {
            let offset = s.cells().display_offset();
            if offset > 0 {
                s.scroll(-i32::try_from(offset).unwrap_or(i32::MAX));
            }
            offset > 0
        })
    };
    if back {
        redraw(t);
    }
    send(app, Cmd::TermInput { host, terminal, bytes });
}

fn modes(t: &Terminal) -> cove_term::Modes {
    t.core.borrow().screen.as_ref().map(Screen::modes).unwrap_or_default()
}

/// A key: Cmd+C copies, Cmd+V pastes, other Cmd keys are the app's; every other key goes to the program, encoded
/// for its modes. The key bar's latched ctrl applies to it.
fn on_key(app: &App, e: &KeyEvent) -> bool {
    let t = &app.term;
    let m = e.modifiers;
    if m.command {
        return match &e.key {
            Key::Character(c) if c.eq_ignore_ascii_case("c") => {
                copy_selection(t);
                true
            }
            Key::Character(c) if c.eq_ignore_ascii_case("v") => {
                paste(app);
                true
            }
            _ => false,
        };
    }
    let ctrl = m.control || t.ctrl.get_untracked();
    let mods = Mods { ctrl, alt: m.alt, shift: m.shift, meta: false };
    let key = match &e.key {
        Key::Named(n) => match named(*n, m.shift) {
            Some(k) => k,
            None => return false,
        },
        Key::Character(s) => {
            let Some(c) = s.chars().next() else {
                return false;
            };
            match &e.text {
                // Typed text as the keyboard made it (Shift and Option included).
                Some(text) if !ctrl => {
                    type_bytes(app, text.clone().into_bytes());
                    t.ctrl.set(false);
                    return true;
                }
                _ => TKey::Char(c),
            }
        }
        _ => return false,
    };
    t.ctrl.set(false);
    type_bytes(app, cove_term::encode_key(key, mods, &modes(t)));
    true
}

/// The terminal key a named key is.
fn named(n: NamedKey, shift: bool) -> Option<TKey> {
    Some(match n {
        NamedKey::Enter => TKey::Enter,
        NamedKey::Tab if shift => TKey::BackTab,
        NamedKey::Tab => TKey::Tab,
        NamedKey::Backspace => TKey::Backspace,
        NamedKey::Escape => TKey::Escape,
        NamedKey::ArrowUp => TKey::Up,
        NamedKey::ArrowDown => TKey::Down,
        NamedKey::ArrowLeft => TKey::Left,
        NamedKey::ArrowRight => TKey::Right,
        NamedKey::Home => TKey::Home,
        NamedKey::End => TKey::End,
        NamedKey::PageUp => TKey::PageUp,
        NamedKey::PageDown => TKey::PageDown,
        NamedKey::Insert => TKey::Insert,
        NamedKey::Delete => TKey::Delete,
        NamedKey::Space => TKey::Char(' '),
        NamedKey::F1 => TKey::F(1),
        NamedKey::F2 => TKey::F(2),
        NamedKey::F3 => TKey::F(3),
        NamedKey::F4 => TKey::F(4),
        NamedKey::F5 => TKey::F(5),
        NamedKey::F6 => TKey::F(6),
        NamedKey::F7 => TKey::F(7),
        NamedKey::F8 => TKey::F(8),
        NamedKey::F9 => TKey::F(9),
        NamedKey::F10 => TKey::F(10),
        NamedKey::F11 => TKey::F(11),
        NamedKey::F12 => TKey::F(12),
        _ => return None,
    })
}

/// The clipboard's text, pasted as the program asked (bracketed when it did).
fn paste(app: &App) {
    if let Some(text) = gui::clipboard::paste() {
        type_bytes(app, cove_term::encode_paste(&text, &modes(&app.term)));
    }
}

/// The selected text; empty without a selection.
fn selected_text(t: &Terminal) -> String {
    let core = t.core.borrow();
    match (core.screen.as_ref(), core.selection) {
        (Some(s), Some((a, b))) => {
            let (from, to) = if (a.line, a.col) <= (b.line, b.col) { (a, b) } else { (b, a) };
            s.selection_text(from, to)
        }
        _ => String::new(),
    }
}

fn copy_selection(t: &Terminal) {
    let text = selected_text(t);
    if !text.is_empty() {
        gui::clipboard::write(text, (), gui::port(|_: (gui::clipboard::Wrote, ())| {}));
    }
}

/// The screen line a viewport row shows.
fn screen_point(t: &Terminal, p: GridPoint) -> Point {
    let offset = t.core.borrow().screen.as_ref().map_or(0, |s| s.cells().display_offset());
    Point {
        line: i32::from(p.row).saturating_sub(i32::try_from(offset).unwrap_or(0)),
        col: p.col,
    }
}

fn mods_of(m: gui::Modifiers) -> Mods {
    Mods { ctrl: m.control, alt: m.alt, shift: m.shift, meta: false }
}

/// The mouse: reported to a program that asked for it (Shift keeps it for selecting), else it selects text.
fn on_mouse(app: &App, e: GridMouse) {
    let t = &app.term;
    if e.kind == MouseKind::Press {
        t.focus.focus();
    }
    let m = modes(t);
    if m.mouse != cove_term::MouseMode::Off && !e.mods.shift && e.pointer != PointerKind::Touch {
        let button = match e.button {
            Some(PointerButton::Secondary) => MouseButton::Right,
            Some(PointerButton::Middle) => MouseButton::Middle,
            _ => MouseButton::Left,
        };
        let kind = match e.kind {
            MouseKind::Press => TMouse::Press(button),
            MouseKind::Release => TMouse::Release(button),
            MouseKind::Drag => TMouse::Drag(button),
            MouseKind::Move => TMouse::Move,
        };
        let ev = MouseEvent { kind, col: e.point.col, row: e.point.row, mods: mods_of(e.mods) };
        if let Some(bytes) = cove_term::encode_mouse(ev, &m) {
            type_bytes(app, bytes);
        }
        return;
    }
    if e.button != Some(PointerButton::Primary) {
        return;
    }
    let at = screen_point(t, e.point);
    let changed = {
        let mut core = t.core.borrow_mut();
        match e.kind {
            MouseKind::Press => {
                let had = core.selection.is_some();
                core.selection = Some((at, at));
                had
            }
            MouseKind::Drag => {
                if let Some((_, end)) = core.selection.as_mut() {
                    *end = at;
                }
                true
            }
            // A click without a drag selects nothing.
            MouseKind::Release => {
                if core.selection.is_some_and(|(a, b)| a == b) {
                    core.selection = None;
                }
                true
            }
            MouseKind::Move => false,
        }
    };
    if changed || e.kind == MouseKind::Press {
        redraw(t);
    }
}

/// The wheel or a finger: to a program that asked for the mouse, as arrow keys on the alternate screen, else the
/// view scrolls back through the scrollback.
fn on_scroll(app: &App, e: GridScroll) {
    let t = &app.term;
    let m = modes(t);
    let n = e.lines.unsigned_abs().min(10);
    if m.mouse != cove_term::MouseMode::Off && e.pointer != PointerKind::Touch {
        let kind = if e.lines < 0 { TMouse::WheelUp } else { TMouse::WheelDown };
        let ev = MouseEvent { kind, col: e.point.col, row: e.point.row, mods: mods_of(e.mods) };
        let bytes: Vec<u8> = (0..n).filter_map(|_| cove_term::encode_mouse(ev, &m)).flatten().collect();
        type_bytes(app, bytes);
    } else if m.alt_screen {
        let key = if e.lines < 0 { TKey::Up } else { TKey::Down };
        let one = cove_term::encode_key(key, Mods::default(), &m);
        type_bytes(app, one.repeat(usize::try_from(n).unwrap_or(0)));
    } else {
        if let Some(s) = t.core.borrow_mut().screen.as_mut() {
            s.scroll(e.lines.saturating_neg());
        }
        redraw(t);
    }
}

// ── the page ─────────────────────────────────────────────────────────────────

/// Terminal `id` of `host` as its host lists it, with its project. Tracks `hosts` when `tracked`.
pub(crate) fn find_terminal(hosts: &[HostView], host: &str, id: &TerminalId) -> Option<(TerminalInfo, Project)> {
    hosts.iter().filter(|h| h.name == host).flat_map(|h| h.projects.iter()).find_map(|p| {
        p.terminals.iter().find(|x| x.id == *id).map(|x| (x.clone(), p.project.clone()))
    })
}

/// The open terminal as its host lists it, with its project.
fn open_info(s: State, t: &Terminal, tracked: bool) -> Option<(TerminalInfo, Project)> {
    let (host, id) = if tracked { t.open.get() } else { t.open.get_untracked() }?;
    let find = |hs: &Vec<HostView>| find_terminal(hs, &host, &id);
    if tracked { s.hosts.with(find) } else { s.hosts.with_untracked(find) }
}

/// A host folder with the user's home as `~`.
pub(crate) fn short_folder(path: &str) -> String {
    for root in ["/Users/", "/home/"] {
        if let Some(rest) = path.strip_prefix(root) {
            return match rest.find('/') {
                Some(at) => format!("~{}", rest.get(at..).unwrap_or("")),
                None => "~".to_owned(),
            };
        }
    }
    path.to_owned()
}

/// "exited · 12m" for a terminal that ended, else its folder.
pub(crate) fn row_detail(x: &TerminalInfo, now: i64) -> String {
    match &x.status {
        TerminalStatus::Running => short_folder(&x.folder),
        TerminalStatus::Exited { at, .. } => format!("exited · {}", present::ago(at, now)),
    }
}

/// The terminal page: its title row over the grid (and on a phone the key bar), the side panel and the bar of
/// tabs on the right.
pub(crate) fn page(app: App) -> Element {
    let t = app.term.clone();
    let side = t.side;
    let narrow = crate::app::narrow;
    let main = {
        let app = app.clone();
        column(0.0)
            .flex_grow(1.0)
            .min_width(0.0)
            .height(pct(100.0))
            .child(title_row(&app))
            .child(dynamic_view(
                move || if narrow() { side.get() } else { None },
                move |tab: &Option<TermTab>| match tab {
                    Some(tab) => panel_body(&app, *tab),
                    None => terminal_body(&app),
                },
            ))
    };
    let a = app.clone();
    row(0.0)
        .named("terminal-page")
        .size(pct(100.0))
        .align_items(Align::Stretch)
        .child(main)
        .child(show(move || !narrow() && side.get().is_some(), move || side_panel(&a)))
        .child(show(move || !narrow(), move || rail(&app)))
        .into_element()
}

/// The grid, and on a phone the key bar under it.
fn terminal_body(app: &App) -> Element {
    let t = app.term.clone();
    let (ka, ta, ma, sa, za) = (app.clone(), app.clone(), app.clone(), app.clone(), app.clone());
    let g = grid(t.model)
        .named("terminal-grid")
        .font_family(FontFamily::GEIST_MONO)
        .font_size(if crate::app::narrow() { PHONE_FONT_SIZE } else { FONT_SIZE })
        .focus(t.focus)
        .on_size(move |cols, rows| sized(&za, cols, rows))
        .on_key(move |e| on_key(&ka, e))
        .on_text(move |s| type_bytes(&ta, s.as_bytes().to_vec()))
        .on_mouse(move |e| on_mouse(&ma, e))
        .on_scroll(move |e| on_scroll(&sa, e));
    // The grid just showed: typing goes to it.
    let focus = t.focus;
    gui::clock::after(Duration::ZERO, move || focus.focus());
    let area = div()
        .flex_grow(1.0)
        .min_height(0.0)
        .padding_x(14.0)
        .padding_y(10.0)
        .background(Color::hex(PAGE_GREY))
        .display(Display::Flex)
        .flex_direction(FlexDirection::Column)
        .child(
            // The grid fills the box it is given and fits its rows to it: a box of a definite size.
            div()
                .flex_grow(1.0)
                .min_height(0.0)
                .position(Position::Relative)
                .child(div().position(Position::Absolute).inset(0.0).child(g)),
        );
    column(0.0)
        .flex_grow(1.0)
        .min_height(0.0)
        .child(grid_menu(app, area))
        .child(show(crate::app::narrow, {
            let app = app.clone();
            move || key_bar(&app)
        }))
        .into_element()
}

/// The grid with its right-click menu: copy and download the selection, paste.
fn grid_menu(app: &App, area: Div) -> Element {
    let t = app.term.clone();
    let (pa, da) = (app.clone(), app.clone());
    let t2 = t.clone();
    context_menu()
        .flex_grow(1.0)
        .min_height(0.0)
        .child(context_menu_trigger(area.flex_grow(1.0).min_height(0.0)))
        .child(
            context_menu_content()
                .child(
                    context_menu_item("Copy", MenuItem::default())
                        .on_select(move |_| copy_selection(&t))
                        .child(icon(Icon::Copy).size(14.0))
                        .child("Copy"),
                )
                .child(
                    context_menu_item("Paste", MenuItem::default())
                        .on_select(move |_| paste(&pa))
                        .child(icon(Icon::Copy).size(14.0))
                        .child("Paste"),
                )
                .child(
                    context_menu_item("Download selection", MenuItem::default())
                        .on_select(move |_| {
                            let path = selected_text(&t2).trim().to_owned();
                            if path.is_empty() {
                                fail("Select a file's path in the terminal to download it");
                            } else {
                                download(&da, path);
                            }
                        })
                        .child(icon(Icon::Download).size(14.0))
                        .child("Download selected path"),
                ),
        )
        .into_element()
}

/// The title row: what runs in the terminal, its folder and host, and Close; on a phone the way back and the view
/// menu.
fn title_row(app: &App) -> Div {
    let (s, t) = (app.s, app.term.clone());
    let th = theme();
    let (t1, t2, t3) = (t.clone(), t.clone(), t.clone());
    let a = app.clone();
    let ended = move || {
        t3.exited.get() || open_info(s, &t3, true).is_some_and(|(x, _)| matches!(x.status, TerminalStatus::Exited { .. }))
    };
    let ended2 = ended.clone();
    let title = move || {
        t1.title.get().or_else(|| open_info(s, &t1, true).map(|(x, _)| x.title)).unwrap_or_else(|| "terminal".to_owned())
    };
    let place = move || {
        let folder = t2.folder.get().or_else(|| open_info(s, &t2, true).map(|(x, _)| x.folder)).unwrap_or_default();
        let host = t2.open.get().map(|(h, _)| host_label(s, &h)).unwrap_or_default();
        let mut words = format!("{} · {host}", short_folder(&folder));
        if ended2() {
            words.push_str(" · exited");
        }
        words
    };
    row(8.0)
        .named("terminal-title")
        .window_drag(true)
        .height(title_row_height)
        .flex_shrink(0.0)
        .padding_x(12.0)
        .border_bottom(1.0)
        .border_color(th.border)
        .child(show(crate::app::narrow, move || {
            button(ButtonVariant::Ghost, ButtonSize::IconSm)
                .named("back")
                .aria_label("Sessions")
                .margin_left(-4.0)
                .child(icon(Icon::ChevronLeft).size(18.0))
                .on_click(move |_| s.list_open.set(true))
        }))
        .child(dynamic_view(ended, |ended: &bool| {
            icon(Icon::SquareTerminal)
                .size(15.0)
                .text_color(if *ended { theme().muted_foreground } else { Color::hex(RUNNING) })
                .into_element()
        }))
        .child(
            text_bound(title)
                .text_size(13.0)
                .font_weight(600)
                .font_family(FontFamily::GEIST_MONO)
                .truncate(true)
                .min_width(0.0)
                .flex_shrink(0.0)
                .max_width(pct(40.0)),
        )
        .child(
            text_bound(place)
                .text_size(12.0)
                .text_color(th.muted_foreground)
                .truncate(true)
                .min_width(0.0)
                .flex_grow(1.0),
        )
        .child(show(crate::app::narrow, {
            let t = t.clone();
            move || view_menu(&t)
        }))
        .child(tooltip(
            button(ButtonVariant::Ghost, ButtonSize::IconXs)
                .named("terminal-close")
                .aria_label("Close terminal")
                .child(icon(Icon::X).size(14.0))
                .on_click(move |_| {
                    if let Some(key) = a.term.open.get_untracked() {
                        close_terminal(&a, key);
                    }
                }),
            text("Close terminal"),
        ))
}

/// Keys a phone keyboard lacks, in a bar over the keyboard; ctrl latches for the next key.
fn key_bar(app: &App) -> Div {
    let th = theme();
    let ctrl = app.term.ctrl;
    let mut r = row(6.0)
        .named("key-bar")
        .height(44.0)
        .flex_shrink(0.0)
        .padding_x(8.0)
        .margin_bottom(|| crate::app::bottom_gap(0.0))
        .border_top(1.0)
        .border_color(th.border)
        .background(th.card)
        .overflow_x(Overflow::Scroll);
    let (accent, muted) = (th.accent, th.muted);
    for k in ["esc", "tab", "ctrl", "↑", "↓", "←", "→", "|", "~", "/"] {
        let app = app.clone();
        let latched = move || k == "ctrl" && ctrl.get();
        r = r.child(
            div()
                .named("key-bar-key")
                .aria_label(k)
                .padding_x(10.0)
                .height(32.0)
                .flex_shrink(0.0)
                .display(Display::Flex)
                .align_items(Align::Center)
                .radius(6.0)
                .cursor(Cursor::Pointer)
                .background(move || if latched() { accent } else { muted })
                .on_click(move |_| bar_key(&app, k))
                .child(text(k).text_size(13.0).font_family(FontFamily::GEIST_MONO)),
        );
    }
    r
}

/// A key of the key bar.
fn bar_key(app: &App, k: &str) {
    let t = &app.term;
    t.focus.focus();
    let key = match k {
        "ctrl" => {
            t.ctrl.update(|c| *c = !*c);
            return;
        }
        "esc" => TKey::Escape,
        "tab" => TKey::Tab,
        "↑" => TKey::Up,
        "↓" => TKey::Down,
        "←" => TKey::Left,
        "→" => TKey::Right,
        other => match other.chars().next() {
            Some(c) => TKey::Char(c),
            None => return,
        },
    };
    let mods = Mods { ctrl: t.ctrl.get_untracked(), ..Mods::default() };
    t.ctrl.set(false);
    type_bytes(app, cove_term::encode_key(key, mods, &modes(t)));
}

// ── the side panel ───────────────────────────────────────────────────────────

/// The bar on the window's right edge: Details, Processes, Ports; a click opens the panel on one, or closes it.
fn rail(app: &App) -> Element {
    let th = theme();
    let side = app.term.side;
    let muted = th.muted;
    column(6.0)
        .named("side-rail")
        .width(44.0)
        .height(pct(100.0))
        .flex_shrink(0.0)
        .align_items(Align::Center)
        .padding_top(move || (title_row_height() - 32.0) / 2.0)
        .background(th.sidebar)
        .border_left(1.0)
        .border_color(th.sidebar_border)
        .children(TABS.iter().map(|&(tab, ic, name, label)| {
            let on = move || side.get() == Some(tab);
            tooltip(
                div()
                    .named(name)
                    .width(32.0)
                    .height(32.0)
                    .radius(8.0)
                    .display(Display::Flex)
                    .align_items(Align::Center)
                    .justify_content(Justify::Center)
                    .cursor(Cursor::Pointer)
                    .background(move || if on() { muted } else { Color::TRANSPARENT })
                    .on_click(move |_| side.update(|s| *s = if *s == Some(tab) { None } else { Some(tab) }))
                    .child(dynamic_view(on, move |on: &bool| {
                        let th = theme();
                        icon(ic)
                            .size(16.0)
                            .text_color(if *on { th.foreground } else { th.muted_foreground })
                            .into_element()
                    })),
                text(label),
            )
            .side(gui::Side::Left)
        }))
        .into_element()
}

/// On a phone, in place of the bar: a menu on the title row naming the view shown (the terminal or a tab) that
/// switches to another, as a session's page does (`side_tabs::view_menu`).
fn view_menu(t: &Terminal) -> Element {
    let side = t.side;
    let key = |tab: Option<TermTab>| match tab {
        None => "terminal",
        Some(TermTab::Details) => "details",
        Some(TermTab::Processes) => "processes",
        Some(TermTab::Ports) => "ports",
    };
    let label = |tab: Option<TermTab>| match tab {
        None => "Terminal",
        Some(tab) => TABS.iter().find(|(x, ..)| *x == tab).map_or("", |(.., l)| l),
    };
    let views = [None, Some(TermTab::Details), Some(TermTab::Processes), Some(TermTab::Ports)];
    dynamic_view(
        move || side.get(),
        move |current: &Option<TermTab>| {
            shadcn::dropdown_menu()
                .child(shadcn::dropdown_menu_trigger(
                    button(ButtonVariant::Ghost, ButtonSize::Sm).named("view-menu").child(
                        row(4.0)
                            .child(text(label(*current)).text_size(13.0).font_weight(600))
                            .child(icon(Icon::ChevronDown).size(14.0).flex_shrink(0.0)),
                    ),
                ))
                .child(
                    shadcn::dropdown_menu_content().child(
                        shadcn::dropdown_menu_radio_group()
                            .default_value(key(*current))
                            .on_change(move |k: String| {
                                if let Some(v) = views.iter().find(|v| key(**v) == k) {
                                    side.set(*v);
                                }
                            })
                            .children(views.iter().map(|v| shadcn::dropdown_menu_radio_item(label(*v), key(*v), false))),
                    ),
                )
                .into_element()
        },
    )
    .into_element()
}

/// The panel beside the grid: the tab's name over its view.
fn side_panel(app: &App) -> Element {
    let th = theme();
    let side = app.term.side;
    let a = app.clone();
    column(0.0)
        .named("side-panel")
        .width(320.0)
        .flex_shrink(0.0)
        .height(pct(100.0))
        .background(th.sidebar)
        .border_left(1.0)
        .border_color(th.sidebar_border)
        .child(
            row(8.0)
                .named("side-heading")
                .window_drag(true)
                .height(title_row_height)
                .flex_shrink(0.0)
                .border_bottom(1.0)
                .border_color(th.border)
                .padding_left(16.0)
                .child(
                    text_bound(move || {
                        side.get()
                            .and_then(|tab| TABS.iter().find(|(x, ..)| *x == tab))
                            .map_or("", |(.., l)| l)
                            .to_owned()
                    })
                    .text_size(13.0)
                    .font_weight(600),
                ),
        )
        .child(dynamic_view(move || side.get(), move |tab: &Option<TermTab>| match tab {
            Some(tab) => panel_body(&a, *tab),
            None => Element::Empty,
        }))
        .into_element()
}

/// A tab's view, scrolling.
fn panel_body(app: &App, tab: TermTab) -> Element {
    let view = match tab {
        TermTab::Details => details(app),
        TermTab::Processes => processes(app),
        TermTab::Ports => ports(app),
    };
    div()
        .width(pct(100.0))
        .flex_grow(1.0)
        .min_height(0.0)
        .overflow_y(Overflow::Scroll)
        .padding(16.0)
        .child(view)
        .into_element()
}

/// Asks with `cmd` for the open terminal now and every `POLL` while the calling view lives.
fn poll(app: &App, cmd: fn(String, TerminalId) -> Cmd) {
    let (app, open) = (app.clone(), app.term.open);
    let tick = Signal::new(0_u64);
    gui::Effect::new(move || {
        let _ = tick.get();
        if let Some((host, terminal)) = open.get() {
            send(&app, cmd(host, terminal));
        }
        gui::clock::after(POLL, move || tick.update(|n| *n = n.wrapping_add(1)));
    });
}

/// Host, folder, shell, started, status and size; Download a file and Upload files.
fn details(app: &App) -> Element {
    let (s, t) = (app.s, app.term.clone());
    use crate::session_details::field;
    let (t1, t2, t3, t4, t5) = (t.clone(), t.clone(), t.clone(), t.clone(), t.clone());
    let path = Signal::new(String::new());
    let (da, ua) = (app.clone(), app.clone());
    column(16.0)
        .named("terminal-details")
        .child(field("Host", text_bound(move || t1.open.get().map(|(h, _)| host_label(s, &h)).unwrap_or_default())))
        .child(field(
            "Folder",
            text_bound(move || {
                t2.folder.get().or_else(|| open_info(s, &t2, true).map(|(x, _)| x.folder)).unwrap_or_default()
            }),
        ))
        .child(field(
            "Shell",
            text_bound(move || {
                t3.title.get().or_else(|| open_info(s, &t3, true).map(|(x, _)| x.title)).unwrap_or_default()
            }),
        ))
        .child(field(
            "Started",
            text_bound(move || {
                let now = s.now.get();
                open_info(s, &t4, true).map(|(x, _)| format!("{} ago", present::ago(&x.created_at, now))).unwrap_or_default()
            }),
        ))
        .child(field(
            "Status",
            text_bound(move || match open_info(s, &t5, true).map(|(x, _)| x.status) {
                Some(TerminalStatus::Exited { code: Some(c), .. }) => format!("Exited with code {c}"),
                Some(TerminalStatus::Exited { code: None, .. }) => "Ended by a signal".to_owned(),
                _ if t5.exited.get() => "Exited".to_owned(),
                _ => "Running".to_owned(),
            }),
        ))
        .child(field(
            "Size",
            text_bound(move || {
                let (c, r) = t.size.get();
                format!("{c}×{r}")
            }),
        ))
        .child(field(
            "Download a file",
            column(6.0)
                .child(shadcn::input().named("download-path").model(path).placeholder("Path on the host"))
                .child(
                    row(0.0).child(
                        button(ButtonVariant::Outline, ButtonSize::Sm)
                            .named("download")
                            .icon_start(icon(Icon::Download).size(14.0))
                            .child("Download…")
                            .on_click(move |_| {
                                let p = path.get_untracked().trim().to_owned();
                                if !p.is_empty() {
                                    download(&da, p);
                                }
                            }),
                    ),
                ),
        ))
        .child(field(
            "Upload files",
            row(0.0).child(
                button(ButtonVariant::Outline, ButtonSize::Sm)
                    .named("upload")
                    .icon_start(icon(Icon::Upload).size(14.0))
                    .child("Upload…")
                    .on_click(move |_| upload(&ua)),
            ),
        ))
        .into_element()
}

/// Asks where to save `path` of the open terminal's host (off the UI thread), then streams it there.
fn download(app: &App, path: String) {
    let Some((host, terminal)) = app.term.open.get_untracked() else {
        return;
    };
    let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let app = app.clone();
    let chosen = gui::mailbox(move |to: Result<Option<std::path::PathBuf>, String>| match to {
        Ok(Some(to)) => send(
            &app,
            Cmd::Download { host: host.clone(), terminal: terminal.clone(), path: path.clone(), to },
        ),
        Ok(None) => {}
        Err(e) => fail(e),
    });
    let spawned = std::thread::Builder::new().name("file-saver".to_owned()).spawn(move || {
        // The window closed: nothing to save for.
        let _ = chosen.send(crate::attach_files::choose_save_path(&name));
    });
    if let Err(e) = spawned {
        fail(format!("Could not ask where to save: {e}"));
    }
}

/// Picks files (off the UI thread) and uploads them to the open terminal, whose host types their paths.
fn upload(app: &App) {
    let Some((host, terminal)) = app.term.open.get_untracked() else {
        return;
    };
    let app = app.clone();
    let picked = gui::mailbox(move |files: Result<Vec<crate::app::Picked>, String>| match files {
        Ok(files) if files.is_empty() => {}
        Ok(files) => {
            let files = files
                .into_iter()
                .map(|(name, bytes)| cove_proto::FileInput {
                    name,
                    data_base64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes),
                })
                .collect();
            send(&app, Cmd::Upload { host: host.clone(), terminal: terminal.clone(), files });
        }
        Err(e) => fail(e),
    });
    let spawned = std::thread::Builder::new().name("file-picker".to_owned()).spawn(move || {
        // The window closed: nothing to upload for.
        let _ = picked.send(crate::attach_images::pick_files());
    });
    if let Err(e) = spawned {
        fail(format!("Could not open the file chooser: {e}"));
    }
}

/// The processes under the shell.
fn processes(app: &App) -> Element {
    poll(app, |host, terminal| Cmd::TerminalProcesses { host, terminal });
    crate::processes_tab::process_list(app.term.processes, "No processes")
}

/// The ports the terminal's processes listen on, each a click from the browser; then the active forwards.
fn ports(app: &App) -> Element {
    poll(app, |host, terminal| Cmd::TerminalPorts { host, terminal });
    let t = app.term.clone();
    let (ports, forwards, open) = (t.ports, t.forwards, t.open);
    let (a, b) = (app.clone(), app.clone());
    column(16.0)
        .named("terminal-ports")
        .child(dynamic_view(move || ports.get(), move |p: &Option<Result<Vec<PortInfo>, String>>| {
            port_list(&a, p.as_ref())
        }))
        .child(dynamic_view(
            move || {
                let open = open.get();
                forwards.with(|f| {
                    f.iter()
                        .filter(|x| open.as_ref().is_some_and(|(h, id)| *h == x.host && *id == x.terminal))
                        .cloned()
                        .collect::<Vec<_>>()
                })
            },
            move |f: &Vec<Forward>| forward_list(&b, f),
        ))
        .into_element()
}

fn note(words: &str) -> Element {
    text(words.to_owned()).text_size(12.0).text_color(theme().muted_foreground).into_element()
}

fn port_list(app: &App, ports: Option<&Result<Vec<PortInfo>, String>>) -> Element {
    let th = theme();
    let ports = match ports {
        None => return note("Reading…"),
        Some(Err(e)) => return note(e),
        Some(Ok(p)) if p.is_empty() => return note("No process in this terminal listens on a TCP port."),
        Some(Ok(p)) => p,
    };
    column(2.0)
        .children(ports.iter().map(|p| {
            let (app, port) = (app.clone(), p.port);
            row(8.0)
                .named("port-row")
                .height(30.0)
                .padding_x(6.0)
                .radius(6.0)
                .cursor(Cursor::Pointer)
                .on_click(move |_| {
                    if let Some((host, terminal)) = app.term.open.get_untracked() {
                        send(&app, Cmd::Forward { host, terminal, port });
                    }
                })
                .child(text(p.port.to_string()).text_size(13.0).font_weight(600).font_family(FontFamily::GEIST_MONO))
                .child(
                    text(format!("{} · {} ({})", p.address, p.command, p.pid))
                        .text_size(12.0)
                        .text_color(th.muted_foreground)
                        .truncate(true)
                        .min_width(0.0)
                        .flex_grow(1.0),
                )
                .child(icon(Icon::ExternalLink).size(14.0).text_color(th.muted_foreground))
        }))
        .into_element()
}

fn forward_list(app: &App, forwards: &[Forward]) -> Element {
    if forwards.is_empty() {
        return Element::Empty;
    }
    let th = theme();
    column(6.0)
        .child(text("Forwarded").text_size(11.0).font_weight(500).text_color(th.muted_foreground))
        .children(forwards.iter().map(|f| {
            let (app, f2) = (app.clone(), f.clone());
            let url = format!("http://localhost:{}", f.local);
            let open_url = url.clone();
            row(8.0)
                .named("forward-row")
                .height(30.0)
                .child(
                    text(format!("{} → {url}", f.port))
                        .text_size(12.0)
                        .font_family(FontFamily::GEIST_MONO)
                        .truncate(true)
                        .min_width(0.0)
                        .flex_grow(1.0)
                        .cursor(Cursor::Pointer)
                        .on_click(move |_| crate::app::open_url(&open_url)),
                )
                .child(
                    button(ButtonVariant::Outline, ButtonSize::Xs).named("forward-stop").child("Stop").on_click(move |_| {
                        app.term.forwards.update(|v| v.retain(|x| *x != f2));
                        send(
                            &app,
                            Cmd::StopForward { host: f2.host.clone(), terminal: f2.terminal.clone(), port: f2.port },
                        );
                    }),
                )
        }))
        .into_element()
}

/// Sets what a `TerminalProcesses` or `TerminalPorts` answer brought, when it is about the open terminal.
pub(crate) fn processes_of(app: &App, host: &str, terminal: &TerminalId, p: Result<SessionProcesses, String>) {
    if app.term.open.with_untracked(|o| o.as_ref().is_some_and(|(h, id)| h == host && id == terminal)) {
        app.term.processes.set(Some(p));
    }
}

pub(crate) fn ports_of(app: &App, host: &str, terminal: &TerminalId, p: Result<Vec<PortInfo>, String>) {
    if app.term.open.with_untracked(|o| o.as_ref().is_some_and(|(h, id)| h == host && id == terminal)) {
        app.term.ports.set(Some(p));
    }
}
