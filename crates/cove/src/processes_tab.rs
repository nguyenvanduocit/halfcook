//! The Processes tab of a session's side panel: its CLI and every process under it, with what each uses; a
//! right click on a process copies its command or pid, restarts the CLI or kills a process under it.
use std::time::Duration;

use cove_proto::{Request, SessionProcesses, SessionStatus};
use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Color, Element, Icon, Signal, div, icon, text};
use shadcn::{
    MenuItem, MenuItemVariant, Toast, ToastKind, context_menu, context_menu_content,
    context_menu_item, context_menu_separator, context_menu_trigger, theme, toast,
};

use crate::app::{App, Pane, column, dot, row, send, send_open};
use crate::conversation::status_of;
use crate::net::Cmd;
use crate::present;

pub(crate) fn processes_tab(app: App, pane: Pane) -> Element {
    let (s, p) = (app.s, pane);
    poll_processes(app.clone(), p);
    column(0.0)
        .named("processes-tab")
        .child(dynamic_view(
            move || {
                (
                    p.processes.with(|x| ProcessView::of(x.as_ref())),
                    status_of(s, p) == Some(SessionStatus::Running),
                )
            },
            move |(view, working): &(ProcessView, bool)| process_box(&app, p, view, *working),
        ))
        .into_element()
}

/// How often the tab asks the host for the session's processes while it shows.
const PROCESS_POLL: Duration = Duration::from_secs(2);

/// Asks for the open session's processes now and every `PROCESS_POLL` while the calling view lives: the
/// effect and its timer belong to it and stop with it.
fn poll_processes(app: App, p: Pane) {
    let tick = Signal::new(0_u64);
    gui::Effect::new(move || {
        let _ = tick.get();
        if let Some((host, session)) = p.open.get() {
            send(&app, Cmd::GetProcesses { host, session });
        }
        gui::clock::after(PROCESS_POLL, move || {
            tick.update(|n| *n = n.wrapping_add(1))
        });
    });
}

/// The light green of a working CLI.
const WORKING: u32 = 0x4ade80;

/// The tab's words, read from the host's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcessView {
    /// "Reading…", why the host did not answer, or that no CLI runs; `None` with a table.
    note: Option<String>,
    rows: Vec<ProcessRow>,
    /// Total CPU and memory, `3.1% CPU · 218 MB`; empty without rows.
    totals: String,
}

/// One process's cells.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcessRow {
    depth: u8,
    /// The tree lines left of the name, one per level under the CLI.
    guides: Vec<Guide>,
    /// Has processes under it: a line drops from under its name to theirs.
    parent: bool,
    name: String,
    args: String,
    pid: u32,
    cpu: String,
    memory: String,
    running: String,
}

impl ProcessView {
    fn of(procs: Option<&Result<SessionProcesses, String>>) -> ProcessView {
        let empty = |note: &str| ProcessView {
            note: Some(note.to_owned()),
            rows: Vec::new(),
            totals: String::new(),
        };
        let x = match procs {
            None => return empty("Reading…"),
            Some(Err(e)) => return empty(e),
            Some(Ok(x)) => x,
        };
        if x.processes.is_empty() {
            return empty(crate::net::NOT_RUNNING);
        }
        let cpu: f32 = x.processes.iter().map(|p| p.cpu_percent).sum();
        let mem: u64 = x.processes.iter().map(|p| p.memory_bytes).sum();
        let depths: Vec<u8> = x.processes.iter().map(|p| p.depth).collect();
        ProcessView {
            note: None,
            rows: x
                .processes
                .iter()
                .enumerate()
                .map(|(i, p)| ProcessRow {
                    depth: p.depth,
                    guides: guides(&depths, i),
                    parent: depths
                        .get(i.saturating_add(1))
                        .is_some_and(|&next| next > p.depth),
                    name: p.name.clone(),
                    args: p.args.clone(),
                    pid: p.pid,
                    cpu: present::percent(p.cpu_percent),
                    memory: present::memory(p.memory_bytes),
                    running: present::duration(p.running_secs),
                })
                .collect(),
            totals: format!("{} CPU · {}", present::percent(cpu), present::memory(mem)),
        }
    }
}

/// One level of tree line left of a process name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Guide {
    /// An ancestor with no later sibling: empty space.
    Blank,
    /// An ancestor with a later sibling: a line passing through, `│`.
    Pass,
    /// The process itself with a later sibling, `├`.
    Tee,
    /// The process itself as the last child, `└`.
    Last,
}

/// The tree lines of row `i` in a depth-first list of `depths`: for each level from 1 to its depth, whether a
/// later row at that level follows before the tree climbs above it.
fn guides(depths: &[u8], i: usize) -> Vec<Guide> {
    let Some(&d) = depths.get(i) else {
        return Vec::new();
    };
    let later = depths.get(i.saturating_add(1)..).unwrap_or_default();
    (1..=d)
        .map(|level| {
            let continues = later.iter().find(|&&x| x <= level) == Some(&level);
            match (level == d, continues) {
                (true, true) => Guide::Tee,
                (true, false) => Guide::Last,
                (false, true) => Guide::Pass,
                (false, false) => Guide::Blank,
            }
        })
        .collect()
}

/// The session's CLI and the processes under it: whether it works, how many there are and what they use, one
/// row each.
fn process_box(app: &App, p: Pane, view: &ProcessView, working: bool) -> Element {
    let t = theme();
    let n = view.rows.len();
    let (word, color) = if working {
        ("Working", Color::hex(WORKING))
    } else {
        ("Idle", t.muted_foreground)
    };
    let header = row(8.0)
        .height(24.0)
        .child(dot(color, 6.0))
        .child(
            text(word)
                .text_size(12.0)
                .font_weight(500)
                .text_color(color),
        )
        // A count only over a table: "0 processes" beside a note would read as a fact the host never told.
        .child(
            text(if view.note.is_some() {
                String::new()
            } else {
                format!("{n} process{}", if n == 1 { "" } else { "es" })
            })
            .text_size(12.0)
            .text_color(t.muted_foreground)
            .flex_grow(1.0),
        )
        .child(
            text(view.totals.clone())
                .text_size(12.0)
                .text_color(t.muted_foreground),
        );
    let body = match &view.note {
        Some(words) => note(words),
        None => process_table(&view.rows, &|x| process_menu(x, &Tree::Session(app, &p))),
    };
    column(8.0)
        .named("processes")
        .child(header)
        .child(body)
        .into_element()
}

/// The open terminal's process tree as `procs` holds it: the shell first, then the processes under it, as a table,
/// or `empty` or why there is none; a right click copies a process's command or pid, or kills one under the shell.
pub(crate) fn process_list(
    app: &App,
    procs: Signal<Option<Result<SessionProcesses, String>>>,
    empty: &'static str,
) -> Element {
    let app = app.clone();
    dynamic_view(
        move || {
            procs.with(|x| match x {
                Some(Ok(x)) if x.processes.is_empty() => ProcessView {
                    note: Some(empty.to_owned()),
                    rows: Vec::new(),
                    totals: String::new(),
                },
                x => ProcessView::of(x.as_ref()),
            })
        },
        move |view: &ProcessView| match &view.note {
            Some(words) => note(words),
            None => column(8.0)
                .named("processes")
                .child(
                    text(view.totals.clone())
                        .text_size(12.0)
                        .text_color(theme().muted_foreground),
                )
                .child(process_table(&view.rows, &|x| process_menu(x, &Tree::Terminal(&app))))
                .into_element(),
        },
    )
    .into_element()
}

/// The process tree as a table: Process, CPU, Memory, Running; `menu` gives each row with its right-click menu.
fn process_table(rows: &[ProcessRow], menu: &dyn Fn(&ProcessRow) -> Element) -> Element {
    let t = theme();
    let head = |v: &str, w: f32| {
        text(v.to_owned())
            .text_size(11.0)
            .text_color(t.muted_foreground)
            .width(w)
            .flex_shrink(0.0)
            .text_align(TextAlign::Right)
            .into_element()
    };
    column(0.0)
        .child(
            row(0.0)
                .height(24.0)
                .child(
                    text("Process")
                        .text_size(11.0)
                        .text_color(t.muted_foreground)
                        .flex_grow(1.0),
                )
                .child(head("CPU", 44.0))
                .child(head("Memory", 60.0))
                .child(head("Running", 52.0)),
        )
        .children(rows.iter().map(menu))
        .into_element()
}

/// Width of one tree level. Names follow their lines with no gap, so a level's line sits at its parent's first
/// letter; the branch stops `GUIDE_GAP` short of the name.
const GUIDE_WIDTH: f32 = 8.0;
const GUIDE_GAP: f32 = 3.0;
/// Where a parent's line starts: just under its name, so it reads as one stroke into the rows below.
const DROP_TOP: f32 = 21.0;

/// One tree level as lines through the row's full height: the upper half carries `│`, `├` and `└` down to the
/// branch, the lower half carries `│` and `├` on to the next row.
fn guide(g: Guide) -> Element {
    let line = theme().border;
    let up = g != Guide::Blank;
    let down = matches!(g, Guide::Pass | Guide::Tee);
    let branch = matches!(g, Guide::Tee | Guide::Last);
    column(0.0)
        .width(GUIDE_WIDTH)
        .height(pct(100.0))
        .flex_shrink(0.0)
        .padding_right(GUIDE_GAP)
        .child(
            div()
                .height(pct(50.0))
                .border_left(if up { 1.0 } else { 0.0 })
                .border_bottom(if branch { 1.0 } else { 0.0 })
                .border_color(line),
        )
        .child(
            div()
                .flex_grow(1.0)
                .border_left(if down { 1.0 } else { 0.0 })
                .border_color(line),
        )
        .into_element()
}

/// One process: its tree lines, name and muted arguments, then CPU, memory and age.
fn proc_row(x: &ProcessRow) -> gui::Div {
    let t = theme();
    let num = |v: &str, w: f32| {
        text(v.to_owned())
            .text_size(12.0)
            .width(w)
            .flex_shrink(0.0)
            .text_align(TextAlign::Right)
            .into_element()
    };
    row(0.0)
        .height(28.0)
        .min_width(0.0)
        .child(
            row(0.0)
                .flex_grow(1.0)
                .height(pct(100.0))
                .min_width(0.0)
                .overflow(Overflow::Hidden)
                .padding_right(4.0)
                .position(Position::Relative)
                .children(x.guides.iter().map(|g| guide(*g)))
                .when(x.parent, |r| {
                    r.child(
                        div()
                            .position(Position::Absolute)
                            .left(f32::from(x.depth) * GUIDE_WIDTH)
                            .top(DROP_TOP)
                            .bottom(0.0)
                            .border_left(1.0)
                            .border_color(t.border),
                    )
                })
                .child(
                    row(6.0)
                        .flex_grow(1.0)
                        .min_width(0.0)
                        .child(
                            text(x.name.clone())
                                .text_size(12.0)
                                .font_weight(600)
                                .truncate(true)
                                .min_width(0.0)
                                .flex_shrink(0.0),
                        )
                        .child(
                            text(x.args.clone())
                                .text_size(12.0)
                                .text_color(t.muted_foreground)
                                .truncate(true)
                                .min_width(0.0),
                        ),
                ),
        )
        .child(num(&x.cpu, 44.0))
        .child(num(&x.memory, 60.0))
        .child(num(&x.running, 52.0))
}

/// Whose process tree a row is in.
enum Tree<'a> {
    Session(&'a App, &'a Pane),
    /// The open terminal's.
    Terminal(&'a App),
}

/// A process row with its right-click menu: copy its command or pid; then Restart CLI on a session's CLI itself,
/// or Kill on a process under the session's CLI or the terminal's shell.
fn process_menu(x: &ProcessRow, tree: &Tree) -> Element {
    let command = if x.args.is_empty() {
        x.name.clone()
    } else {
        format!("{} {}", x.name, x.args)
    };
    let pid = x.pid;
    let content = context_menu_content()
        .child(
            context_menu_item("Copy command", MenuItem::default())
                .on_select(move |_| copy("Command copied", command.clone()))
                .child(icon(Icon::Copy).size(14.0))
                .child("Copy command"),
        )
        .child(
            context_menu_item("Copy PID", MenuItem::default())
                .on_select(move |_| copy("PID copied", pid.to_string()))
                .child(icon(Icon::Copy).size(14.0))
                .child("Copy PID"),
        );
    let kill = |on: Box<dyn Fn()>| {
        context_menu_item(
            "Kill",
            MenuItem::default().variant(MenuItemVariant::Destructive),
        )
        .on_select(move |_| on())
        .child(icon(Icon::X).size(14.0))
        .child("Kill")
    };
    let content = match *tree {
        Tree::Session(app, &p) if x.depth == 0 => {
            let app = app.clone();
            content.child(context_menu_separator()).child(
                context_menu_item("Restart CLI", MenuItem::default())
                    .on_select(move |_| send_open(&app, p, |session| Request::RestartCli { session }))
                    .child(icon(Icon::RotateCcw).size(14.0))
                    .child("Restart CLI"),
            )
        }
        Tree::Session(app, &p) => {
            let app = app.clone();
            content.child(context_menu_separator()).child(kill(Box::new(move || {
                send_open(&app, p, |session| Request::KillProcess { session, pid });
            })))
        }
        // The shell: closing the terminal ends it.
        Tree::Terminal(_) if x.depth == 0 => content,
        Tree::Terminal(app) => {
            let app = app.clone();
            content
                .child(context_menu_separator())
                .child(kill(Box::new(move || crate::terminal_page::kill_process(&app, pid))))
        }
    };
    context_menu()
        .child(context_menu_trigger(proc_row(x)))
        .child(content)
        .into_element()
}

/// Puts `value` on the clipboard and says so.
fn copy(said: &str, value: String) {
    gui::clipboard::write(
        value.clone(),
        (),
        gui::port(|_: (gui::clipboard::Wrote, ())| {}),
    );
    toast(Toast::new(ToastKind::Success, said).description(value));
}

/// A muted line in place of the table, for when there is no table to show.
fn note(words: &str) -> Element {
    div()
        .child(
            text(words.to_owned())
                .text_size(12.0)
                .text_color(theme().muted_foreground),
        )
        .into_element()
}
