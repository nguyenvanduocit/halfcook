//! The Details tab of a session's side panel: a recap of where it stands, its link and folder, the account it uses,
//! and the latest rate limit and error.
use cove_proto::{Request, SessionAccount, SessionStatus};
use gui::component::{dynamic_view, show};
use gui::prelude::*;
use gui::{Color, Div, Element, FontFamily, Icon, div, icon, text, text_bound};
use shadcn::{ButtonSize, ButtonVariant, SelectSize, button, select, theme};

use crate::account_pool::Choice;
use crate::app::{AMBER, App, Pane, State, column, row, send_open};
use crate::conversation::{open_session_info, status_of};
use crate::present;

pub(crate) fn session_details(app: App, pane: Pane) -> Element {
    let (s, p) = (app.s, pane);
    let picker_app = app.clone();
    column(16.0)
        .named("session-details")
        .child(recap_field(app.clone(), p))
        .child(field("Link", link(p)))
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
        .into_element()
}

/// The recap with a button that asks for a new one; the old words stay until the new ones come.
fn recap_field(app: App, p: Pane) -> Div {
    let s = app.s;
    let t = theme();
    column(4.0)
        .child(
            row(4.0)
                .child(
                    text_bound(move || recap_label(s, p))
                        .text_size(11.0)
                        .font_weight(500)
                        .text_color(t.muted_foreground)
                        .flex_grow(1.0),
                )
                .child(
                    button(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .named("make-recap")
                        .aria_label("Make a new recap")
                        .flex_shrink(0.0)
                        .disabled(move || {
                            recapping(s, p)
                                || matches!(
                                    status_of(s, p),
                                    Some(SessionStatus::Running | SessionStatus::WaitingForUser)
                                )
                        })
                        .child(dynamic_view(
                            move || recapping(s, p),
                            |busy: &bool| {
                                icon(if *busy {
                                    Icon::LoaderCircle
                                } else {
                                    Icon::RefreshCw
                                })
                                .size(14.0)
                                .text_color(theme().foreground)
                                .into_element()
                            },
                        ))
                        .on_click(move |_| {
                            let Some((host, session)) = p.open.get_untracked() else {
                                return;
                            };
                            s.recapping.update(|r| {
                                r.insert((host.clone(), session.0.clone()));
                            });
                            crate::app::send(&app, crate::net::Cmd::Recap { host, session });
                        }),
                ),
        )
        .child(div().text_size(12.0).child(dynamic_view(
            move || p.transcript.with(|t| t.header().recap.clone()),
            |recap: &Option<crate::view::Recap>| recap_text(recap.as_ref()),
        )))
}

/// Whether the open session is making a recap the owner asked for.
fn recapping(s: State, p: Pane) -> bool {
    p.open.with(|o| {
        o.as_ref()
            .is_some_and(|(h, id)| s.recapping.with(|r| r.contains(&(h.clone(), id.0.clone()))))
    })
}

/// The recap's words, muted once a prompt came after it.
fn recap_text(recap: Option<&crate::view::Recap>) -> Element {
    let Some(r) = recap else {
        return div().into_element();
    };
    let t = theme();
    text(r.text.clone())
        .named("session-recap")
        .width(pct(100.0))
        .text_color(if r.stale {
            t.muted_foreground
        } else {
            t.foreground
        })
        .into_element()
}

/// "Recap · 4m ago", and "· before the last prompt" once a prompt came after it; the age follows the app's
/// minute clock. While a new one is made it says so.
fn recap_label(s: State, p: Pane) -> String {
    if recapping(s, p) {
        return "Recap · making a new one…".to_owned();
    }
    let now = s.now.get();
    let (age, stale) = p.transcript.with(|t| {
        t.header()
            .recap
            .as_ref()
            .map(|r| (present::ago(&r.at, now), r.stale))
            .unwrap_or_default()
    });
    let age = match age.as_str() {
        "" => String::new(),
        "now" => " · just now".to_owned(),
        age => format!(" · {age} ago"),
    };
    let stale = if stale {
        " · before the last prompt"
    } else {
        ""
    };
    format!("Recap{age}{stale}")
}

/// The session's `cove://` link with a button that copies it, for pointing another agent at it.
fn link(p: Pane) -> Div {
    let open = move || p.open.get();
    row(4.0)
        .child(
            text_bound(move || {
                open()
                    .map(|(h, id)| crate::app::session_link(&h, &id))
                    .unwrap_or_default()
            })
            .font_family(FontFamily::GEIST_MONO)
            .truncate(true)
            .min_width(0.0),
        )
        .child(
            button(ButtonVariant::Ghost, ButtonSize::IconSm)
                .named("copy-link")
                .aria_label("Copy link")
                .flex_shrink(0.0)
                .child(icon(Icon::Copy).size(14.0))
                .on_click(move |_| {
                    if let Some((h, id)) = p.open.get_untracked() {
                        crate::app::copy_session_link(&h, &id);
                    }
                }),
        )
}

/// A small muted label over its value.
pub(crate) fn field(label: &str, value: impl IntoElement) -> Div {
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
