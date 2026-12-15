//! A pane's session's details, in a panel on the right of its conversation: its status, where it runs, the
//! account it uses, its background tasks, and the latest rate limit and error.
use cove_proto::{Request, SessionAccount, SessionStatus, TaskInfo};
use gui::component::{dynamic_view, show};
use gui::prelude::*;
use gui::{Color, Div, Element, div, text, text_bound};
use shadcn::{SelectSize, select, theme};

use crate::account_pool::Choice;
use crate::app::{AMBER, App, BLUE, Pane, State, column, dot, row, send_open, status_color};
use crate::conversation::{open_session_info, status_of};
use crate::present;

pub(crate) const WIDTH: f32 = 260.0;

pub(crate) fn session_details(app: App, pane: Pane) -> Element {
    let (s, p) = (app.s, pane);
    let t = theme();
    column(0.0)
        .named("session-details")
        .width(WIDTH)
        .flex_shrink(0.0)
        .height(pct(100.0))
        .background(t.sidebar)
        .border_left(1.0)
        .border_color(t.sidebar_border)
        .child(
            row(0.0)
                .min_height(36.0)
                .padding_x(16.0)
                .child(text("Details").font_weight(600).text_size(13.0)),
        )
        .child(
            column(16.0)
                .flex_grow(1.0)
                .min_height(0.0)
                .overflow_y(Overflow::Scroll)
                .padding_x(16.0)
                .padding_top(8.0)
                .padding_bottom(16.0)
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
                            .with(|o| o.as_ref().map(|(h, _)| present::host_label(h).to_owned()))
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
                        move |choices: &Vec<Choice>| {
                            account_picker(app.clone(), p, choices.clone())
                        },
                    ),
                ))
                .child(show(
                    move || p.transcript.with(|t| !t.header().running_tasks.is_empty()),
                    move || {
                        field_bound(
                            move || {
                                let n = p.transcript.with(|t| t.header().running_tasks.len());
                                format!("Background task{}", if n == 1 { "" } else { "s" })
                            },
                            dynamic_view(
                                move || p.transcript.with(|t| t.header().running_tasks.clone()),
                                move |tasks: &Vec<TaskInfo>| {
                                    column(4.0)
                                        .children(tasks.iter().map(|task| task_row(p, task)))
                                        .into_element()
                                },
                            ),
                        )
                    },
                ))
                .child(show(
                    move || p.transcript.with(|t| t.header().rate_limit_until.is_some()),
                    move || {
                        field(
                            "Rate limited until",
                            text_bound(move || {
                                p.transcript.with(|t| {
                                    t.header().rate_limit_until.clone().unwrap_or_default()
                                })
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
                )),
        )
        .into_element()
}

/// A background task; an agent's opens it in this pane, a shell's has nothing to open.
fn task_row(s: Pane, task: &TaskInfo) -> Element {
    let Some(tool_id) = task.tool_use_id.clone().filter(|_| task.kind.holds_turn()) else {
        return text(task.description.clone())
            .text_color(theme().muted_foreground)
            .into_element();
    };
    let i = Interaction::new();
    text(task.description.clone())
        .interaction(i)
        .text_color(Color::hex(BLUE))
        .underline(i.hover(false, true))
        .cursor(Cursor::Pointer)
        .on_click(move |_| s.agent_open.set(Some(tool_id.clone())))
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
