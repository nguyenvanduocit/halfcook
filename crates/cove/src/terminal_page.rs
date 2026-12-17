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
    ButtonSize, ButtonVariant, MenuItem, PanelConstraints, ResizableOptions, Toast, ToastKind, button, context_menu,
    context_menu_content, context_menu_item, context_menu_trigger, menu_row_if, resizable_panel_group, theme, toast, tooltip,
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
/// The smallest a terminal larger than the box is scaled to.
const MIN_FONT_SIZE: f32 = 5.0;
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
    /// The cells the page's box fits at the grid's own font size: the size this app asks the host for.
    size: Signal<(u16, u16)>,
    /// The terminal's size, as its host sets it (its size owner's): the emulator's and the grid's.
    term_size: Signal<(u16, u16)>,
    /// The page's box for the grid, in logical pixels.
    area: Signal<(f32, f32)>,
    /// What the right-click menu's Download takes: the selection, else the path-like word right-clicked.
    menu_path: Signal<Option<String>>,
    /// The program asked for mouse reports: a right click goes to it, not to the menu.
    mouse_mode: Signal<bool>,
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
    /// The cell the mouse was last over, for the right-click menu.
    hover: Option<GridPoint>,
    /// The size the last grid measured, for the next terminal to open at.
    last_size: Option<(u16, u16)>,
    /// The grid each terminal showed when it was left, by host and id.
    seen: HashMap<(String, String), GridModel>,
    /// The theme's text colour, for the terminal's default foreground (read where the theme is, as the grid is
    /// made; a redraw runs outside it).
    foreground: Color,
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
            term_size: Signal::new((0, 0)),
            area: Signal::new((0.0, 0.0)),
            menu_path: Signal::new(None),
            mouse_mode: Signal::new(false),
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
        t.term_size.set((0, 0));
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

/// The page's box fits `cols` × `rows` at the grid's font size: attach at that size, or ask the host for it. The
/// host's size owner decides the terminal's size, which comes back as a `Resize` frame; the emulator follows that,
/// never this.
fn sized(app: &App, cols: u16, rows: u16) {
    let t = &app.term;
    if cols == 0 || rows == 0 || t.size.get_untracked() == (cols, rows) {
        return;
    }
    t.size.set((cols, rows));
    let attached = {
        let mut core = t.core.borrow_mut();
        core.last_size = Some((cols, rows));
        core.attached
    };
    if !attached {
        attach(app, (cols, rows));
        return;
    }
    if let Some((host, terminal)) = t.open.get_untracked() {
        send(app, Cmd::ResizeTerminal { host, terminal, cols, rows });
    }
}

/// The grid's box is `width` × `height`: what it fits at `font` is the size this app asks for.
fn measured(app: &App, width: f32, height: f32, font: f32) {
    app.term.area.set((width, height));
    let (cw, ch) = gui::grid::cell_size(FontFamily::GEIST_MONO, font);
    sized(app, fit(width, cw), fit(height, ch));
}

/// Whole cells of `cell` in `len`, as the grid counts them (at least one).
fn fit(len: f32, cell: f32) -> u16 {
    if cell <= 0.0 || !len.is_finite() {
        return 1;
    }
    let n = (len / cell).floor().clamp(1.0, f32::from(u16::MAX));
    // In range by the clamp just above.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = n as u16;
    n
}

/// The font size that shows a `cols` × `rows` terminal whole in `area`, at most `font`: a terminal its owner made
/// larger than this app's box shows scaled down, a smaller one at `font` with the page around it.
fn fitting_font((cols, rows): (u16, u16), (width, height): (f32, f32), font: f32) -> f32 {
    if cols == 0 || rows == 0 || width <= 0.0 || height <= 0.0 {
        return font;
    }
    let fits = |size: f32| {
        let (cw, ch) = gui::grid::cell_size(FontFamily::GEIST_MONO, size);
        f32::from(cols) * cw <= width && f32::from(rows) * ch <= height
    };
    // Quarter points, so a box a pixel wider makes no new grid.
    let mut size = font;
    while size > MIN_FONT_SIZE && !fits(size) {
        size -= 0.25;
    }
    size.max(MIN_FONT_SIZE)
}

/// A frame of terminal `terminal` of `host` arrived.
pub(crate) fn on_frame(app: &App, host: &str, terminal: &TerminalId, frame: Frame) {
    let t = &app.term;
    if !t.open.with_untracked(|o| o.as_ref().is_some_and(|(h, id)| h == host && id == terminal)) {
        return;
    }
    let mut core = t.core.borrow_mut();
    match frame {
        Frame::SnapshotBegin { cols, rows, .. } => {
            core.pending = Some(Screen::new(cols, rows, SCROLLBACK));
            t.term_size.set((cols, rows));
        }
        Frame::SnapshotChunk(bytes) => {
            if let Some(s) = core.pending.as_mut() {
                s.feed(&bytes);
                let _ = s.take_replies();
            }
        }
        Frame::SnapshotEnd => {
            if let Some(s) = core.pending.take() {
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
        Frame::Resize { cols, rows } => {
            let Core { screen, pending, .. } = &mut *core;
            for s in [screen.as_mut(), pending.as_mut()].into_iter().flatten() {
                s.resize(cols, rows);
            }
            t.term_size.set((cols, rows));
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

/// The host no longer has the terminal: the page leaves it, and its ports are no longer forwarded.
pub(crate) fn gone(app: &App, host: &str, terminal: &TerminalId) {
    if app.term.open.with_untracked(|o| o.as_ref().is_some_and(|(h, id)| h == host && id == terminal)) {
        leave(app);
    }
    stop_forwards(app, host, terminal);
}

/// Closes terminal `key` on its host; the page leaves it now, its row goes once the host lists it gone.
pub(crate) fn close_terminal(app: &App, key: TermKey) {
    let (host, terminal) = key;
    gone(app, &host, &terminal);
    request(app, host, Request::CloseTerminal { terminal });
}

/// Stops forwarding every port of `terminal`: its listeners here close, and the connections they carry end.
fn stop_forwards(app: &App, host: &str, terminal: &TerminalId) {
    let mut stopped = Vec::new();
    app.term.forwards.update(|f| {
        f.retain(|x| {
            let ours = x.host == host && x.terminal == *terminal;
            if ours {
                stopped.push(x.port);
            }
            !ours
        });
    });
    for port in stopped {
        send(app, Cmd::StopForward { host: host.to_owned(), terminal: terminal.clone(), port });
    }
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
    let defaults = (core.foreground, Color::hex(PAGE_GREY));
    let cells: Vec<Vec<GridCell>> =
        (0..rows).map(|y| view.row(y).iter().map(|c| grid_cell(c, defaults)).collect()).collect();
    let shown_selection = selection.and_then(|(a, b)| shown(a, b, offset, rows));
    let (title, folder) = (screen.title().filter(|x| !x.is_empty()), screen.cwd());
    let mouse = screen.modes().mouse != cove_term::MouseMode::Off;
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
    if t.mouse_mode.get_untracked() != mouse {
        t.mouse_mode.set(mouse);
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

/// A cell's colour: the page's own for the terminal's default (`None`), so the grid sits on the page as the chat
/// does; any colour a program set, black included, as it is.
fn color(c: Option<cove_term::Rgb>, default: Color) -> Color {
    c.map_or(default, |c| Color::hex(u32::from(c.r) << 16 | u32::from(c.g) << 8 | u32::from(c.b)))
}

/// One emulator cell as the grid draws it, the terminal's default colours as `defaults` (foreground, background).
fn grid_cell(c: &cove_term::Cell, defaults: (Color, Color)) -> GridCell {
    let f = c.flags;
    let spacer = f.intersects(CellFlags::WIDE_CHAR_SPACER | CellFlags::LEADING_WIDE_CHAR_SPACER);
    let text = if spacer || f.contains(CellFlags::HIDDEN) {
        CellText::BLANK
    } else {
        CellText::with_combining(c.ch, c.extra.as_deref().unwrap_or(""))
    };
    let (mut fg, mut bg) = (color(c.fg, defaults.0), color(c.bg, defaults.1));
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

/// The clipboard's files or image upload to the terminal, whose host pastes their paths at the prompt; its text is
/// pasted as the program asked (bracketed when it did). Files first: a file copied in the Finder also puts its icon
/// and name on the clipboard.
fn paste(app: &App) {
    if let Some(paths) = gui::clipboard::paste_files() {
        upload_paths(app, paths);
    } else if let Some(image) = gui::clipboard::paste_image() {
        let name = if image.mime == "image/jpeg" { "pasted.jpg" } else { "pasted.png" };
        upload(app, vec![(name.to_owned(), image.bytes)]);
    } else if let Some(text) = gui::clipboard::paste() {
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

/// What Download takes when the menu opens over `p`: the selection, else the path-like word under the pointer.
fn menu_target(t: &Terminal, p: GridPoint) -> Option<String> {
    let selected = selected_text(t);
    if !selected.trim().is_empty() {
        return Some(selected.trim().to_owned());
    }
    let at = screen_point(t, p);
    let core = t.core.borrow();
    let s = core.screen.as_ref()?;
    let last = t.term_size.get_untracked().0.saturating_sub(1);
    let line = s.selection_text(Point { line: at.line, col: 0 }, Point { line: at.line, col: last });
    path_word(&line, usize::from(at.col))
}

/// The word of `line` at character `col`, split on whitespace, without quotes around it or a trailing `:` or `,`;
/// `None` on a blank.
fn path_word(line: &str, col: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.get(col).is_none_or(|c| c.is_whitespace()) {
        return None;
    }
    let start = chars.get(..col)?.iter().rposition(|c| c.is_whitespace()).map_or(0, |i| i.saturating_add(1));
    let end = chars.get(col..)?.iter().position(|c| c.is_whitespace()).map_or(chars.len(), |i| col.saturating_add(i));
    let word: String = chars.get(start..end)?.iter().collect();
    const QUOTES: [char; 3] = ['\'', '"', '`'];
    let word = word.trim_matches(QUOTES).trim_end_matches([':', ',']).trim_matches(QUOTES);
    (!word.is_empty()).then(|| word.to_owned())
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
    if e.kind == MouseKind::Move {
        t.core.borrow_mut().hover = Some(e.point);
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

/// The terminal page: its title row over the grid (and on a phone the key bar), beside the side panel as the
/// session page has it (resizable, 70/30), and the bar of tabs on the right. On a phone one shows at a time: the
/// terminal, or the tab its view menu picks.
pub(crate) fn page(app: App) -> Element {
    let side = app.term.side;
    let narrow = crate::app::narrow;
    let main = {
        let app = app.clone();
        move || {
            let a = app.clone();
            column(0.0)
                .size(pct(100.0))
                .child(title_row(&app))
                .child(
                    div().flex_grow(1.0).min_height(0.0).display(Display::Flex).flex_direction(FlexDirection::Column).child(
                        dynamic_view(
                            move || if narrow() { side.get() } else { None },
                            move |tab: &Option<TermTab>| match tab {
                                Some(tab) => side_panel(&a, *tab),
                                None => terminal_body(&a),
                            },
                        ),
                    ),
                )
                .into_element()
        }
    };
    let a = app.clone();
    row(0.0)
        .named("terminal-page")
        .size(pct(100.0))
        .align_items(Align::Stretch)
        .child(
            div().flex_grow(1.0).min_width(0.0).height(pct(100.0)).child(dynamic_view(
                move || if narrow() { None } else { side.get() },
                move |tab: &Option<TermTab>| {
                    let Some(tab) = *tab else {
                        return main();
                    };
                    let (main, a) = (main.clone(), a.clone());
                    resizable_panel_group(
                        gui::Bind::default_value(vec![70.0, 30.0]),
                        ResizableOptions::default(),
                        move |cx| {
                            cx.group(
                                |d| d,
                                [
                                    cx.panel(0, PanelConstraints::default(), main()),
                                    cx.handle(0, false, false),
                                    cx.panel(
                                        1,
                                        PanelConstraints::default(),
                                        div().named("terminal-side").height(pct(100.0)).child(side_panel(&a, tab)),
                                    ),
                                ],
                            )
                        },
                    )
                    .into_element()
                },
            )),
        )
        .child(show(move || !narrow(), move || rail(&app)))
        .into_element()
}

/// The grid at `font`: the terminal at its host's size, from the box's top left. A right click goes to the program
/// when it asked for the `mouse`, else to the menu around the grid.
fn grid_at(app: &App, font: f32, mouse: bool) -> Element {
    let t = app.term.clone();
    let (ka, ta, ma, sa) = (app.clone(), app.clone(), app.clone(), app.clone());
    // The grid just showed: typing goes to it.
    let focus = t.focus;
    gui::clock::after(Duration::ZERO, move || focus.focus());
    grid(t.model)
        .named("terminal-grid")
        .font_family(FontFamily::GEIST_MONO)
        .font_size(font)
        .secondary_clicks(mouse)
        .focus(t.focus)
        .on_key(move |e| on_key(&ka, e))
        .on_text(move |s| type_bytes(&ta, s.as_bytes().to_vec()))
        .on_mouse(move |e| on_mouse(&ma, e))
        .on_scroll(move |e| on_scroll(&sa, e))
        .into_element()
}

/// The grid, and on a phone the key bar under it.
fn terminal_body(app: &App) -> Element {
    let t = app.term.clone();
    t.core.borrow_mut().foreground = theme().foreground;
    let font = if crate::app::narrow() { PHONE_FONT_SIZE } else { FONT_SIZE };
    let (za, ga, da) = (app.clone(), app.clone(), app.clone());
    let accent = theme().primary;
    let (term_size, area_px) = (t.term_size, t.area);
    // The terminal at its owner's size: scaled down when that is larger than this box, the page around it when smaller.
    let mouse_mode = t.mouse_mode;
    let g = dynamic_view(
        move || (fitting_font(term_size.get(), area_px.get(), font).to_bits(), mouse_mode.get()),
        move |(bits, mouse): &(u32, bool)| grid_at(&ga, f32::from_bits(*bits), *mouse),
    );
    let area = div()
        .flex_grow(1.0)
        .min_height(0.0)
        .padding_x(14.0)
        .padding_y(10.0)
        .background(Color::hex(PAGE_GREY))
        .display(Display::Flex)
        .flex_direction(FlexDirection::Column)
        .position(Position::Relative)
        // Files dragged in from the Finder upload to the terminal, whose host types their paths.
        .on_drop_files(move |d| upload_paths(&da, d.paths.clone()))
        .child(
            // The grid fills the box it is given and fits its rows to it: a box of a definite size.
            div()
                .flex_grow(1.0)
                .min_height(0.0)
                .position(Position::Relative)
                .on_measured(move |p| measured(&za, p.bounds.width, p.bounds.height, font))
                // Below the smallest font a terminal wider than the box is cut at its edge, never drawn past it.
                .child(div().position(Position::Absolute).inset(0.0).overflow(Overflow::Hidden).child(g)),
        )
        .child(show(gui::environment::files_hovering, move || drop_hint(accent)));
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

/// Over the grid while files are dragged over the window: dropping them uploads them.
fn drop_hint(accent: Color) -> Div {
    div()
        .named("terminal-drop")
        .position(Position::Absolute)
        .inset(6.0)
        .radius(8.0)
        .border(2.0)
        .border_color(accent)
        .background(accent.opacity(0.08))
        .display(Display::Flex)
        .align_items(Align::Center)
        .justify_content(Justify::Center)
        .child(text("Drop to upload to the terminal").text_size(13.0).font_weight(600).text_color(accent))
}

/// The grid with its right-click menu: copy, paste, and download the selection or the path right-clicked.
fn grid_menu(app: &App, area: Div) -> Element {
    let t = app.term.clone();
    let (pa, da) = (app.clone(), app.clone());
    let menu_path = t.menu_path;
    let opened = t.clone();
    context_menu()
        // Read as it opens: the menu's rows follow what it opened on.
        .on_open_change(move |open: bool| {
            if open {
                let hover = opened.core.borrow().hover;
                opened.menu_path.set(hover.and_then(|p| menu_target(&opened, p)));
            }
        })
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
                // Desktop only: a phone has no Downloads folder to save into yet.
                .child(menu_row_if(
                    move || !cfg!(target_os = "ios") && menu_path.get_untracked().is_some(),
                    context_menu_item("Download", MenuItem::default())
                        .on_select(move |_| {
                            if let Some(path) = menu_path.get_untracked() {
                                download(&da, path);
                            }
                        })
                        .child(icon(Icon::Download).size(14.0))
                        .child(text_bound(move || {
                            format!("Download {}", menu_path.get().as_deref().map(file_name).unwrap_or_default())
                        })),
                )),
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

/// The bar on the window's right edge, the session page's (`side_tabs`): Details, Processes, Ports; a click opens
/// the panel on one, or closes it.
fn rail(app: &App) -> Element {
    let side = app.term.side;
    crate::side_tabs::rail_frame()
        .children(TABS.iter().map(|&(tab, ic, name, label)| {
            crate::side_tabs::rail_button(
                name,
                ic,
                label,
                move || side.get() == Some(tab),
                move || side.update(|s| *s = if *s == Some(tab) { None } else { Some(tab) }),
            )
        }))
        .into_element()
}

/// A view's key in the view menu, and its name.
fn view_key(tab: Option<TermTab>) -> &'static str {
    match tab {
        None => "terminal",
        Some(TermTab::Details) => "details",
        Some(TermTab::Processes) => "processes",
        Some(TermTab::Ports) => "ports",
    }
}

fn view_label(tab: Option<TermTab>) -> &'static str {
    match tab {
        None => "Terminal",
        Some(tab) => TABS.iter().find(|(x, ..)| *x == tab).map_or("", |(.., l)| l),
    }
}

/// On a phone, in place of the bar: the session page's view menu (`side_tabs::view_picker`) over the terminal and
/// its tabs.
fn view_menu(t: &Terminal) -> Element {
    let side = t.side;
    let all = [None, Some(TermTab::Details), Some(TermTab::Processes), Some(TermTab::Ports)];
    let views: Vec<(String, String)> =
        all.iter().map(|v| (view_label(*v).to_owned(), view_key(*v).to_owned())).collect();
    dynamic_view(
        move || side.get(),
        move |current: &Option<TermTab>| {
            crate::side_tabs::view_picker(&views, view_key(*current), move |k: String| {
                if let Some(v) = all.iter().find(|v| view_key(**v) == k) {
                    side.set(*v);
                }
            })
        },
    )
    .into_element()
}

/// The panel on `tab`, the session page's (`side_tabs::panel_frame`): the tab's name over its view.
fn side_panel(app: &App, tab: TermTab) -> Element {
    let view = match tab {
        TermTab::Details => details(app),
        TermTab::Processes => processes(app),
        TermTab::Ports => ports(app),
    };
    crate::side_tabs::panel_frame(move || view_label(Some(tab)).to_owned(), view)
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

/// Host, folder, shell, started, status and size.
fn details(app: &App) -> Element {
    let (s, t) = (app.s, app.term.clone());
    use crate::session_details::field;
    let (t1, t2, t3, t4, t5) = (t.clone(), t.clone(), t.clone(), t.clone(), t.clone());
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
                let (c, r) = t.term_size.get();
                format!("{c}×{r}")
            }),
        ))
        .into_element()
}

/// Saves `path` of the open terminal's host as `~/Downloads/<name>`, numbered as a browser numbers it when the name
/// is taken; a toast says when it is there.
fn download(app: &App, path: String) {
    let Some((host, terminal)) = app.term.open.get_untracked() else {
        return;
    };
    let Some(home) = std::env::var_os("HOME") else {
        fail("No home folder to download into");
        return;
    };
    let dir = std::path::Path::new(&home).join("Downloads");
    let to = free_path(&dir, file_name(&path), |p| p.exists());
    send(app, Cmd::Download { host, terminal, path, to });
}

/// The last component of a host path, as a name a folder of this Mac takes (`download` for `.`, `..` or nothing).
fn file_name(path: &str) -> &str {
    match path.rsplit(['/', '\\']).find(|n| !n.is_empty()) {
        Some("." | "..") | None => "download",
        Some(name) => name,
    }
}

/// `dir/name`, or when that is taken `name (2)`, `name (3)`… before its extension.
fn free_path(dir: &std::path::Path, name: &str, taken: impl Fn(&std::path::Path) -> bool) -> std::path::PathBuf {
    let first = dir.join(name);
    if !taken(&first) {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };
    (2u32..)
        .map(|n| match ext {
            Some(ext) => dir.join(format!("{stem} ({n}).{ext}")),
            None => dir.join(format!("{stem} ({n})")),
        })
        .find(|p| !taken(p))
        .unwrap_or(first)
}

/// Says `name` was not uploaded, and why.
fn not_uploaded(name: &str, why: &str) {
    toast(Toast::new(ToastKind::Warning, format!("{name} not uploaded")).description(why));
}

/// Uploads `files` to the open terminal in one request, as a prompt carries its files; its host stores them and
/// pastes their paths at the prompt. A file past the composer's limits is refused with the composer's reason.
fn upload(app: &App, files: Vec<crate::app::Picked>) {
    let Some((host, terminal)) = app.term.open.get_untracked() else {
        return;
    };
    if ended(app) {
        return;
    }
    let mut total = 0usize;
    let mut taken = Vec::new();
    for (name, bytes) in files {
        if let Some(why) = crate::attach_files::refusal(taken.len(), total.saturating_add(bytes.len())) {
            not_uploaded(&name, &why);
            continue;
        }
        total = total.saturating_add(bytes.len());
        taken.push(cove_proto::FileInput {
            name,
            data_base64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes),
        });
    }
    if !taken.is_empty() {
        send(app, Cmd::Upload { host, terminal, files: taken });
    }
}

/// Uploads the files at `paths` (dropped on the page, or pasted), read off the UI thread; one the limits refuse is
/// never read.
fn upload_paths(app: &App, paths: Vec<std::path::PathBuf>) {
    if app.term.open.get_untracked().is_none() || ended(app) {
        return;
    }
    let app = app.clone();
    let read = gui::mailbox(move |(files, refused): (Vec<crate::app::Picked>, Vec<(String, String)>)| {
        for (name, why) in refused {
            not_uploaded(&name, &why);
        }
        upload(&app, files);
    });
    let spawned = std::thread::Builder::new().name("file-upload".to_owned()).spawn(move || {
        let (mut files, mut refused, mut total) = (Vec::new(), Vec::new(), 0usize);
        for path in paths {
            let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            let len = match std::fs::metadata(&path) {
                Ok(m) if m.is_file() => usize::try_from(m.len()).unwrap_or(usize::MAX),
                Ok(_) => {
                    refused.push((name, "Only files upload, not folders.".to_owned()));
                    continue;
                }
                Err(e) => {
                    refused.push((name, format!("Could not read it: {e}")));
                    continue;
                }
            };
            if let Some(why) = crate::attach_files::refusal(files.len(), total.saturating_add(len)) {
                refused.push((name, why));
                continue;
            }
            match std::fs::read(&path) {
                Ok(bytes) => {
                    total = total.saturating_add(bytes.len());
                    files.push((name, bytes));
                }
                Err(e) => refused.push((name, format!("Could not read it: {e}"))),
            }
        }
        // The window closed: nothing to upload for.
        let _ = read.send((files, refused));
    });
    if let Err(e) = spawned {
        fail(format!("Could not read the files: {e}"));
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
    // On the iPhone a forward would open Safari, which sends cove to the background where its listener stops: the
    // ports are listed, and opened from a Mac.
    let forwards = !cfg!(target_os = "ios");
    column(2.0)
        .children(ports.iter().map(|p| {
            let (app, port) = (app.clone(), p.port);
            let r = row(8.0)
                .named("port-row")
                .height(30.0)
                .padding_x(6.0)
                .radius(6.0)
                .child(text(p.port.to_string()).text_size(13.0).font_weight(600).font_family(FontFamily::GEIST_MONO))
                .child(
                    text(format!("{} · {} ({})", p.address, p.command, p.pid))
                        .text_size(12.0)
                        .text_color(th.muted_foreground)
                        .truncate(true)
                        .min_width(0.0)
                        .flex_grow(1.0),
                );
            if !forwards {
                return r;
            }
            r.cursor(Cursor::Pointer)
                .on_click(move |_| {
                    if let Some((host, terminal)) = app.term.open.get_untracked() {
                        send(&app, Cmd::Forward { host, terminal, port });
                    }
                })
                .child(icon(Icon::ExternalLink).size(14.0).text_color(th.muted_foreground))
        }))
        .children((!forwards).then(|| {
            div()
                .margin_top(8.0)
                .child(note("Open ports from cove on a Mac; iPhone needs an in-app browser first"))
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
