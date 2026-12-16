//! The Processes tab of a session's side panel: its CLI and every process under it, with what each uses, and
//! Interrupt and Restart CLI where they act.
use std::time::Duration;

use cove_proto::{Request, SessionProcesses, SessionStatus};
use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Color, Element, Signal, div, text};
use shadcn::{ButtonSize, ButtonVariant, button, theme};

use crate::app::{App, GREEN, Pane, column, dot, row, send, send_open};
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

/// The process box's words, read from the host's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcessView {
    /// "Reading…", why the host did not answer, or that no CLI runs; `None` with a table.
    note: Option<String>,
    rows: Vec<ProcessRow>,
    /// Total CPU and memory, `3.1% CPU · 218 MB`; empty without rows.
    totals: String,
    /// `Claude Code 2.1.348`, or empty.
    version: String,
}

/// One process's cells.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcessRow {
    depth: u8,
    name: String,
    args: String,
    pid: String,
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
            version: String::new(),
        };
        let x = match procs {
            None => return empty("Reading…"),
            Some(Err(e)) => return empty(e),
            Some(Ok(x)) => x,
        };
        let version = x
            .cli_version
            .as_ref()
            .map(|v| format!("Claude Code {v}"))
            .unwrap_or_default();
        if x.processes.is_empty() {
            return ProcessView {
                version,
                ..empty(crate::net::NOT_RUNNING)
            };
        }
        let cpu: f32 = x.processes.iter().map(|p| p.cpu_percent).sum();
        let mem: u64 = x.processes.iter().map(|p| p.memory_bytes).sum();
        ProcessView {
            note: None,
            rows: x
                .processes
                .iter()
                .map(|p| ProcessRow {
                    depth: p.depth,
                    name: p.name.clone(),
                    args: p.args.clone(),
                    pid: p.pid.to_string(),
                    cpu: present::percent(p.cpu_percent),
                    memory: present::memory(p.memory_bytes),
                    running: present::duration(p.running_secs),
                })
                .collect(),
            totals: format!("{} CPU · {}", present::percent(cpu), present::memory(mem)),
            version,
        }
    }
}

/// The session's CLI and the processes under it: whether it works, how many there are and what they use, one
/// row each, then the CLI's version with Interrupt and Restart CLI.
fn process_box(app: &App, p: Pane, view: &ProcessView, working: bool) -> Element {
    let t = theme();
    let n = view.rows.len();
    let (word, color) = if working {
        ("Working", Color::hex(WORKING))
    } else {
        ("Idle", t.muted_foreground)
    };
    let header = row(8.0)
        .padding_x(12.0)
        .height(36.0)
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
        None => process_table(&view.rows),
    };
    let (interrupt_app, restart_app) = (app.clone(), app.clone());
    let cli_runs = !view.rows.is_empty();
    let footer = working || cli_runs || !view.version.is_empty();
    column(0.0)
        .named("process-box")
        .radius(10.0)
        .border(1.0)
        .border_color(t.border)
        .overflow(Overflow::Hidden)
        .child(header)
        .when(working, |c| {
            c.child(
                div()
                    .height(2.0)
                    .width(pct(100.0))
                    .background(Color::hex(GREEN)),
            )
        })
        .child(body)
        .when(footer, |c| c.child(
            row(8.0)
                .padding_x(12.0)
                .padding_bottom(12.0)
                .child(
                    text(view.version.clone())
                        .text_size(11.0)
                        .text_color(t.muted_foreground)
                        .truncate(true)
                        .min_width(0.0)
                        .flex_grow(1.0),
                )
                // Each button only where it acts: Interrupt during a turn, Restart CLI while a CLI runs.
                .when(working, |r| {
                    r.child(
                        button(ButtonVariant::Outline, ButtonSize::Sm)
                            .named("process-interrupt")
                            .child("Interrupt")
                            .on_click(move |_| {
                                send_open(&interrupt_app, p, |session| Request::Interrupt { session });
                            }),
                    )
                })
                .when(cli_runs, |r| {
                    r.child(
                        button(ButtonVariant::Outline, ButtonSize::Sm)
                            .named("process-restart")
                            .child("Restart CLI")
                            .on_click(move |_| {
                                send_open(&restart_app, p, |session| Request::RestartCli { session });
                            }),
                    )
                }),
        ))
        .into_element()
}

/// The process tree as a table: Process, PID, CPU, Memory, Running.
fn process_table(rows: &[ProcessRow]) -> Element {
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
        .padding_x(12.0)
        .padding_y(8.0)
        .child(
            row(0.0)
                .height(24.0)
                .child(
                    text("Process")
                        .text_size(11.0)
                        .text_color(t.muted_foreground)
                        .flex_grow(1.0),
                )
                .child(head("PID", 52.0))
                .child(head("CPU", 44.0))
                .child(head("Memory", 60.0))
                .child(head("Running", 52.0)),
        )
        .children(rows.iter().map(proc_row))
        .into_element()
}

/// One process: its name and muted arguments, indented under its parent, then pid, CPU, memory and age.
fn proc_row(x: &ProcessRow) -> Element {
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
        .child(
            row(6.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .overflow(Overflow::Hidden)
                .padding_right(4.0)
                .padding_left(f32::from(x.depth.min(6)) * 14.0)
                .when(x.depth > 0, |r| {
                    r.child(text("└").text_size(12.0).text_color(t.muted_foreground))
                })
                .child(
                    text(x.name.clone())
                        .text_size(12.0)
                        .font_weight(600)
                        .nowrap(true)
                        .flex_shrink(0.0),
                )
                .child(
                    text(x.args.clone())
                        .text_size(12.0)
                        .text_color(t.muted_foreground)
                        .truncate(true)
                        .min_width(0.0),
                ),
        )
        .child(num(&x.pid, 52.0))
        .child(num(&x.cpu, 44.0))
        .child(num(&x.memory, 60.0))
        .child(num(&x.running, 52.0))
        .into_element()
}

/// A muted line inside the process box, for when there is no table to show.
fn note(words: &str) -> Element {
    div()
        .padding_x(12.0)
        .padding_y(10.0)
        .child(
            text(words.to_owned())
                .text_size(12.0)
                .text_color(theme().muted_foreground),
        )
        .into_element()
}
