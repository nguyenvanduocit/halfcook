//! The Details tab of a session's side panel: its status, where it runs, the account it uses, the latest rate
//! limit and error, and its CLI's process tree with Interrupt and Restart CLI.
use std::time::Duration;

use cove_proto::{Request, SessionAccount, SessionProcesses, SessionStatus};
use gui::component::{dynamic_view, show};
use gui::prelude::*;
use gui::{Color, Div, Element, Signal, div, text, text_bound};
use shadcn::{ButtonSize, ButtonVariant, SelectSize, button, select, theme};

use crate::account_pool::Choice;
use crate::app::{AMBER, App, GREEN, Pane, State, column, dot, row, send, send_open, status_color};
use crate::conversation::{open_session_info, status_of};
use crate::net::Cmd;
use crate::present;

pub(crate) fn session_details(app: App, pane: Pane) -> Element {
    let (s, p) = (app.s, pane);
    poll_processes(app.clone(), p);
    let picker_app = app.clone();
    column(16.0)
        .named("session-details")
        .child(field(
            "Status",
            dynamic_view(
                move || status_of(s, p),
                |st: &Option<SessionStatus>| status_line(*st),
            ),
        ))
        .child(field(
            "Host",
            text_bound(move || {
                p.open
                    .with(|o| o.as_ref().map(|(h, _)| crate::app::host_label(s, h)))
                    .unwrap_or_default()
            }),
        ))
        .child(field(
            "Folder",
            text_bound(move || {
                open_session_info(s, p)
                    .map(|(_, p)| p.path)
                    .unwrap_or_default()
            }),
        ))
        .child(field_bound(
            move || account_title(s, p),
            dynamic_view(
                move || account_choices(s, p),
                move |choices: &Vec<Choice>| account_picker(picker_app.clone(), p, choices.clone()),
            ),
        ))
        .child(show(
            move || p.transcript.with(|t| t.header().rate_limit_until.is_some()),
            move || {
                field(
                    "Rate limited until",
                    text_bound(move || {
                        p.transcript
                            .with(|t| t.header().rate_limit_until.clone().unwrap_or_default())
                    })
                    .text_color(Color::hex(AMBER)),
                )
            },
        ))
        .child(show(
            move || p.transcript.with(|t| t.header().last_error.is_some()),
            move || {
                field(
                    "Last error",
                    text_bound(move || {
                        let h = p
                            .open
                            .with(|o| o.as_ref().map(|(h, _)| h.clone()))
                            .unwrap_or_default();
                        p.transcript.with(|t| match &t.header().last_error {
                            Some((kind, msg)) => present::error_action(*kind, &h)
                                .unwrap_or_else(|| present::cut(msg, 160)),
                            None => String::new(),
                        })
                    })
                    .text_color(theme().destructive),
                )
            },
        ))
        .child(column(6.0).child(label("Process")).child(dynamic_view(
            move || {
                (
                    p.processes.with(|x| ProcessView::of(x.as_ref())),
                    status_of(s, p) == Some(SessionStatus::Running),
                )
            },
            move |(view, working): &(ProcessView, bool)| process_box(&app, p, view, *working),
        )))
        .into_element()
}

/// How often the details ask the host for the session's processes while they show.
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

/// The muted label over a field.
fn label(words: &str) -> Element {
    text(words.to_owned())
        .text_size(11.0)
        .font_weight(500)
        .text_color(theme().muted_foreground)
        .into_element()
}

/// A small muted label over its value.
fn field(label: &str, value: impl IntoElement) -> Div {
    field_bound(
        {
            let label = label.to_owned();
            move || label.clone()
        },
        value,
    )
}

/// `field` with a label that follows state.
fn field_bound(label: impl Fn() -> String + 'static, value: impl IntoElement) -> Div {
    let t = theme();
    column(4.0)
        .child(
            text_bound(label)
                .text_size(11.0)
                .font_weight(500)
                .text_color(t.muted_foreground),
        )
        .child(div().text_size(12.0).child(value))
}

/// The status's dot and word.
fn status_line(st: Option<SessionStatus>) -> Element {
    match st {
        Some(st) => {
            let c = status_color(st);
            row(6.0)
                .child(dot(c, 6.0))
                .child(
                    text(present::status_word(st))
                        .font_weight(500)
                        .text_color(c),
                )
                .into_element()
        }
        None => text("Unknown")
            .text_color(theme().muted_foreground)
            .into_element(),
    }
}

/// "Account" while the session's CLI runs, else "Last account": the seat belongs to that process.
fn account_title(s: State, p: Pane) -> String {
    let active = matches!(
        status_of(s, p),
        Some(SessionStatus::Running | SessionStatus::WaitingForUser)
    );
    if active { "Account" } else { "Last account" }.to_owned()
}

/// The value the account picker shows for "let the pool choose".
const AUTOMATIC: &str = "*";

/// The recorded seat of the open session, if it ran on one.
fn recorded_seat(p: Pane) -> Option<String> {
    match p.transcript.with(|t| t.header().account.clone())? {
        SessionAccount::Seat(id) => Some(id),
        SessionAccount::HostLogin => None,
    }
}

/// The seats the open session's host can run it on; empty when the host has no accounts set up.
fn account_choices(s: State, p: Pane) -> Vec<Choice> {
    let host = p.open.with(|o| o.as_ref().map(|(h, _)| h.clone()));
    let current = recorded_seat(p);
    s.hosts.with(|hosts| {
        hosts
            .iter()
            .find(|h| Some(&h.name) == host.as_ref())
            .map(|h| crate::account_pool::choices(&h.accounts, current.as_deref()))
            .unwrap_or_default()
    })
}

/// The recorded account, and a picker to move the session to another seat when the host has any.
fn account_picker(app: App, p: Pane, choices: Vec<Choice>) -> Element {
    let s = app.s;
    if choices.is_empty() {
        return text_bound(move || {
            account_label(s, p).unwrap_or_else(|| "Not recorded".to_owned())
        })
        .into_element();
    }
    select(
        gui::Bind::value(move || Some(recorded_seat(p).unwrap_or_else(|| AUTOMATIC.to_owned())))
            .on_change(move |v: Option<String>| {
                let seat = v.filter(|v| v != AUTOMATIC);
                if seat.is_some() && seat == recorded_seat(p) {
                    return;
                }
                send_open(&app, p, |session| Request::SetAccount { session, seat });
            }),
        move |cx| {
            let choices = choices.clone();
            vec![
                cx.value("Account"),
                cx.content(move |c| {
                    std::iter::once(c.item(AUTOMATIC, "Automatic").finish())
                        .chain(choices.into_iter().map(|choice| {
                            let status = choice.status;
                            c.item(choice.id, choice.label)
                                .body(move || vec![seat_status(&status)])
                                .finish()
                        }))
                        .collect()
                })
                .min_width(260.0)
                .finish(),
            ]
        },
    )
    .size(SelectSize::Sm)
    .into_element()
}

/// A seat's pool status, muted at the end of its picker row.
fn seat_status(status: &str) -> Element {
    div()
        .flex_grow(1.0)
        .display(Display::Flex)
        .justify_content(Justify::End)
        .child(
            text(status.to_owned())
                .text_size(11.0)
                .text_color(theme().muted_foreground)
                .nowrap(true),
        )
        .into_element()
}

/// The account the session's CLI uses, as recorded. A seat belongs to a specific CLI process: never infer it
/// from the pool's current load.
fn account_label(s: State, p: Pane) -> Option<String> {
    match p.transcript.with(|t| t.header().account.clone())? {
        SessionAccount::HostLogin => Some("Host login".to_owned()),
        SessionAccount::Seat(id) => {
            let host = p.open.with(|o| o.as_ref().map(|(h, _)| h.clone()));
            Some(s.hosts.with(|hosts| {
                hosts
                    .iter()
                    .find(|h| Some(&h.name) == host.as_ref())
                    .map_or_else(
                        || id.clone(),
                        |h| crate::account_pool::display_name(&h.accounts, &id),
                    )
            }))
        }
    }
}
