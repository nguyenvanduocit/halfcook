//! Per-host pool settings. Hosts of one pool group exchange tokens through the client (`net::sync_accounts`);
//! the seat list and status never carry them.
use std::collections::{BTreeMap, BTreeSet};

use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Color, Div, Element, Signal, div, text};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use shadcn::{ButtonSize, ButtonVariant, button, input, theme};

use crate::app::{AMBER, App, GREEN, column, dot, fail, row, send};
use crate::net::Cmd;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Seat {
    id: String,
    label: String,
    status: String,
    configured: bool,
    unavailable: bool,
}

#[derive(Default, Deserialize)]
struct Roster {
    group: Option<String>,
    seats: BTreeMap<String, String>,
}

fn valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

pub(crate) fn describe(
    local: bool,
    production: bool,
    group: Option<&str>,
    mut ids: BTreeSet<String>,
    counts: &BTreeMap<String, u32>,
    unavailable: &BTreeMap<String, cove_proto::ErrorKind>,
) -> Vec<Seat> {
    let roster: Roster = production
        .then(|| std::fs::read(cove_net::default_host_dir().join("pool.json")).ok())
        .flatten()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default();
    let matching = roster
        .group
        .as_ref()
        .filter(|name| Some(format!("{:x}", Sha256::digest(name)).as_str()) == group);
    if local {
        ids.extend(roster.seats.keys().cloned());
    }
    let mut rows: Vec<_> = ids
        .into_iter()
        .filter(|id| valid(id))
        .map(|id| {
            let label = if local || matching.is_some() {
                roster.seats.get(&id).cloned().unwrap_or_default()
            } else {
                String::new()
            };
            let key = matching.map(|name| format!("{:x}", Sha256::digest(format!("{name}\0{id}"))));
            let load = key.as_ref().and_then(|key| counts.get(key));
            let problem = key.as_ref().and_then(|key| unavailable.get(key));
            let status = match (problem, load) {
                (Some(cove_proto::ErrorKind::AuthExpired), _) => "Sign in again".to_owned(),
                (Some(cove_proto::ErrorKind::RateLimited), _) => "Rate limited".to_owned(),
                (_, Some(0)) => "Configured".to_owned(),
                (_, Some(n)) => format!("In use · {n}"),
                (_, None) if matching.is_some() => "Needs setup".to_owned(),
                _ => "Status unavailable".to_owned(),
            };
            Seat {
                id,
                label,
                status,
                configured: load.is_some(),
                unavailable: problem.is_some(),
            }
        })
        .collect();
    rows.sort_by(|a, b| (&a.label, &a.id).cmp(&(&b.label, &b.id)));
    rows
}

pub(crate) fn display_name(seats: &[Seat], id: &str) -> String {
    seats
        .iter()
        .find(|seat| seat.id == id && !seat.label.is_empty())
        .map_or_else(|| id.to_owned(), |seat| seat.label.clone())
}

/// A seat a session can be moved to, with its pool status ("In use · 2", "Rate limited", ...).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Choice {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) status: String,
}

/// The seats a session on this host can switch to: set up and not unavailable, plus `current` so the picker can
/// show it whatever its status.
pub(crate) fn choices(seats: &[Seat], current: Option<&str>) -> Vec<Choice> {
    seats
        .iter()
        .filter(|seat| (seat.configured && !seat.unavailable) || Some(seat.id.as_str()) == current)
        .map(|seat| Choice {
            id: seat.id.clone(),
            label: if seat.label.is_empty() {
                seat.id.clone()
            } else {
                seat.label.clone()
            },
            status: seat.status.clone(),
        })
        .collect()
}

pub(crate) fn panel(app: App, host_name: String) -> Div {
    let (s, isolated) = (app.s, app.local);
    let syncer = app.clone();
    let query = Signal::new(String::new());
    let selected = Signal::new(None::<(String, String)>);
    let removing = Signal::new(None::<(String, String)>);
    let adding = Signal::new(false);
    let t = theme();
    column(12.0)
        .named("account-pool")
        .child(
            row(8.0)
                .child(text("Account Pool").text_size(16.0).font_weight(600).flex_grow(1.0))
                .child(
                    button(ButtonVariant::Outline, ButtonSize::Xs)
                        .child("Add account")
                        .on_click(move |_| adding.set(true)),
                )
                .child(
                    button(ButtonVariant::Outline, ButtonSize::Xs)
                        .child("Sync accounts")
                        .on_click(move |_| send(&syncer, Cmd::SyncAccounts)),
                ),
        )
        .child(
            text("Hosts in the same pool group share seat IDs, workload and tokens. A token set up on one host reaches the others within a minute.")
                .text_size(13.0)
                .text_color(t.muted_foreground),
        )
        .child(input().model(query).placeholder("Search email or seat ID"))
        .child(dynamic_view(
            move || {
                let host = host_name.clone();
                let pool = s.hosts.with(|hs| {
                    hs.iter()
                        .find(|h| h.name == host && h.up)
                        .map(|h| (h.pool.clone(), h.accounts.clone(), h.platform.clone(), h.label.clone(), h.local))
                });
                (host, pool, query.get(), selected.get(), removing.get(), adding.get())
            },
            move |(host, pool, q, active, doomed, add)| {
                let Some((summary, seats, platform, label, local)) = pool else {
                    return text("Host disconnected. Reconnect to see its accounts.").into_element();
                };
                let q = q.trim().to_lowercase();
                let filtered: Vec<_> = seats
                    .iter()
                    .filter(|x| x.id.contains(&q) || x.label.to_lowercase().contains(&q))
                    .collect();
                let mut body = column(8.0).child(
                    row(6.0)
                        .child(text(summary.clone()).text_size(12.0).text_color(theme().muted_foreground))
                        .child(div().flex_grow(1.0))
                        .child(text(format!("{} of {}", filtered.len(), seats.len())).text_size(12.0)),
                );
                if *add {
                    body = body.child(add_form(label, *local, seats, platform, isolated, adding));
                }
                if filtered.is_empty() {
                    let reason = if !seats.is_empty() {
                        "No matching accounts."
                    } else if summary.is_empty() {
                        "No shared seat list available."
                    } else {
                        "No imported seats on this host."
                    };
                    return body.child(text(reason).text_size(13.0)).into_element();
                }
                if let Some((target, id)) = active
                    && target == host
                    && let Some(seat) = filtered.iter().find(|x| x.id == *id)
                {
                    body = body.child(setup(label, *local, seat, platform, isolated, selected));
                }
                if let Some((target, id)) = doomed
                    && target == host
                    && let Some(seat) = filtered.iter().find(|x| x.id == *id)
                {
                    body = body.child(confirm_remove(
                        app.clone(), label, *local, seat, platform, isolated, removing));
                }
                let mut list = column(0.0)
                    .max_height(312.0)
                    .overflow_y(Overflow::Scroll)
                    .border(1.0)
                    .border_color(theme().border)
                    .radius(10.0);
                for (i, seat) in filtered.into_iter().enumerate() {
                    let key = (host.clone(), seat.id.clone());
                    let doomed = key.clone();
                    let title = if seat.label.is_empty() {
                        seat.id.clone()
                    } else {
                        seat.label.clone()
                    };
                    list = list.child(
                        row(10.0)
                            .named("pool-seat")
                            .padding_x(12.0)
                            .height(52.0)
                            .flex_shrink(0.0)
                            .when(i > 0, |r| r.border_top(1.0).border_color(theme().border))
                            .child(dot(Color::hex(if seat.configured && !seat.unavailable { GREEN } else { AMBER }), 7.0))
                            .child(
                                column(2.0)
                                    .flex_grow(1.0)
                                    .min_width(0.0)
                                    .child(text(title).text_size(13.0).font_weight(500).truncate(true))
                                    .when(!seat.label.is_empty(), |r| {
                                        r.child(
                                            text(seat.id.clone())
                                                .text_size(11.0)
                                                .text_color(theme().muted_foreground)
                                                .truncate(true),
                                        )
                                    }),
                            )
                            .child(text(seat.status.clone()).text_size(12.0).text_color(theme().muted_foreground))
                            .child(
                                button(ButtonVariant::Outline, ButtonSize::Xs)
                                    .child(if seat.configured { "Reconnect" } else { "Set up" })
                                    .on_click(move |_| selected.set(Some(key.clone()))),
                            )
                            .when(seat.configured, |r| {
                                r.child(
                                    button(ButtonVariant::Ghost, ButtonSize::Xs)
                                        .child("Remove")
                                        .on_click(move |_| removing.set(Some(doomed.clone()))),
                                )
                            }),
                    );
                }
                body.child(list).into_element()
            },
        ))
}

fn setup(
    label: &str,
    local: bool,
    seat: &Seat,
    platform: &str,
    isolated: bool,
    selected: Signal<Option<(String, String)>>,
) -> Element {
    let id = seat.id.as_str();
    let title = if seat.label.is_empty() {
        id
    } else {
        seat.label.as_str()
    };
    let mut box_view = column(10.0)
        .padding(14.0)
        .border(1.0)
        .border_color(theme().border)
        .radius(10.0)
        .child(
            row(8.0)
                .child(
                    text(format!("Set up {title}"))
                        .text_size(13.0)
                        .font_weight(600)
                        .flex_grow(1.0)
                        .truncate(true),
                )
                .child(
                    button(ButtonVariant::Ghost, ButtonSize::Xs)
                        .child("Close")
                        .on_click(move |_| selected.set(None)),
                ),
        );
    if isolated {
        return box_view
            .child(text("Setup is disabled for a custom development socket."))
            .into_element();
    }
    if local {
        let entry = Signal::new(String::new());
        let id = id.to_owned();
        let saved = Signal::new(false);
        box_view = box_view
            .child(
                text("Paste a Claude Code OAuth setup token for this account. Saving replaces its local token on this Mac.")
                    .text_size(13.0),
            )
            .child(
                row(8.0)
                    .child(
                        div().flex_grow(1.0).min_width(0.0).child(
                            input()
                                .input_type(gui::InputType::Password)
                                .model(entry)
                                .placeholder("OAuth setup token"),
                        ),
                    )
                    .child(
                        button(ButtonVariant::Default, ButtonSize::Sm)
                            .child("Save on this Mac")
                            .disabled(move || entry.with(|value| value.trim().is_empty()))
                            .on_click(move |_| {
                                let mut value = String::new();
                                entry.update(|v| value = std::mem::take(v));
                                saved.set(false);
                                if value.trim().chars().any(char::is_whitespace)
                                    || value.trim().is_empty()
                                    || value.trim().starts_with(['{', '['])
                                {
                                    fail("Enter one setup token, without spaces or JSON.");
                                    return;
                                }
                                match save_local(&id, None, value.trim()) {
                                    Ok(()) => saved.set(true),
                                    Err(_) => fail("Could not save the token. Check the local cove-host installation."),
                                }
                            }),
                    ),
            )
            .child(
                gui::text_bound(move || {
                    if saved.get() {
                        "Saved locally. The host checks authorization on the next Claude launch.".to_owned()
                    } else {
                        "Need a new token? Run claude setup-token in Terminal.".to_owned()
                    }
                })
                .text_size(12.0)
                .text_color(theme().muted_foreground),
            );
    } else {
        let (shell, command) = match platform {
            "windows" => (
                "PowerShell",
                format!(r#"& "$HOME\cove-bin\cove-host.exe" account add -- {id}"#),
            ),
            "macos" => (
                "Terminal",
                format!(r#""$HOME/cove-bin/cove-host" account add -- {id}"#),
            ),
            _ => {
                return box_view
                    .child(text("Update cove-host on this machine to enable setup."))
                    .into_element();
            }
        };
        let copied = Signal::new(false);
        box_view=box_view
            .child(text(format!("On {}, run this command in {shell}. Paste the OAuth setup token at the hidden prompt. To create one, run claude setup-token first.",label)).text_size(13.0))
            .child(crate::app::mono(command.clone()))
            .child(row(8.0).child(button(ButtonVariant::Outline,ButtonSize::Sm)
                .child(gui::text_bound(move ||if copied.get(){"Copied".to_owned()}else{format!("Copy {shell} command")}))
                .on_click(move |_|gui::clipboard::write(command.clone(),(),gui::port(move |(wrote,()):(gui::clipboard::Wrote,())|match wrote{
                    Ok(())=>copied.set(true),
                    Err(_)=>fail("Could not copy the setup command."),
                })))));
    }
    box_view.into_element()
}

/// Asks before removing a seat: on this Mac the local CLI removes it, on another host the user runs the command there.
/// Either way the hosts sharing the pool drop the account on their next sync.
fn confirm_remove(
    app: App,
    label: &str,
    local: bool,
    seat: &Seat,
    platform: &str,
    isolated: bool,
    removing: Signal<Option<(String, String)>>,
) -> Element {
    let id = seat.id.clone();
    let title = if seat.label.is_empty() {
        seat.id.as_str()
    } else {
        seat.label.as_str()
    };
    let box_view = column(10.0)
        .padding(14.0)
        .border(1.0)
        .border_color(theme().border)
        .radius(10.0)
        .child(
            row(8.0)
                .child(text(format!("Remove {title}")).text_size(13.0).font_weight(600).flex_grow(1.0).truncate(true))
                .child(
                    button(ButtonVariant::Ghost, ButtonSize::Xs)
                        .child("Cancel")
                        .on_click(move |_| removing.set(None)),
                ),
        )
        .child(
            text("Every host sharing this pool drops the account and its token. Sessions running on it finish their current Claude process. Adding the account again brings it back.")
                .text_size(13.0),
        );
    if isolated {
        return box_view
            .child(text("Removal is disabled for a custom development socket."))
            .into_element();
    }
    if local {
        return box_view
            .child(
                row(8.0).child(
                    button(ButtonVariant::Destructive, ButtonSize::Sm)
                        .child("Remove from pool")
                        .on_click(move |_| match remove_local(&id) {
                            Ok(()) => {
                                removing.set(None);
                                send(&app, Cmd::SyncAccounts);
                            }
                            Err(_) => fail("Could not remove the account. Check the local cove-host installation."),
                        }),
                ),
            )
            .into_element();
    }
    let (shell, command) = match platform {
        "windows" => (
            "PowerShell",
            format!(r#"& "$HOME\cove-bin\cove-host.exe" account remove -- {id}"#),
        ),
        "macos" => (
            "Terminal",
            format!(r#""$HOME/cove-bin/cove-host" account remove -- {id}"#),
        ),
        _ => {
            return box_view
                .child(text("Update cove-host on this machine to enable removal."))
                .into_element();
        }
    };
    let copied = Signal::new(false);
    box_view
        .child(text(format!("On {label}, run this command in {shell}.")).text_size(13.0))
        .child(crate::app::mono(command.clone()))
        .child(
            row(8.0).child(
                button(ButtonVariant::Outline, ButtonSize::Sm)
                    .child(gui::text_bound(move || {
                        if copied.get() {
                            "Copied".to_owned()
                        } else {
                            format!("Copy {shell} command")
                        }
                    }))
                    .on_click(move |_| {
                        gui::clipboard::write(
                            command.clone(),
                            (),
                            gui::port(
                                move |(wrote, ()): (gui::clipboard::Wrote, ())| match wrote {
                                    Ok(()) => copied.set(true),
                                    Err(_) => fail("Could not copy the remove command."),
                                },
                            ),
                        );
                    }),
            ),
        )
        .into_element()
}

/// Removes `id` through the installed CLI, which records the removal for the pool's sync.
fn remove_local(id: &str) -> std::io::Result<()> {
    use std::io::Error;
    let home = std::env::var_os("HOME").ok_or_else(|| Error::other("no home"))?;
    let status =
        std::process::Command::new(std::path::PathBuf::from(home).join(".cargo/bin/cove-host"))
            .args(["account", "remove", "--", id])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::other("remove failed"))
    }
}

/// An email the add command can carry unquoted in a shell: letters, digits and `._%+-` around one `@`.
fn valid_email(email: &str) -> bool {
    let allowed = |part: &str, extra: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    email.len() <= 254
        && email.split_once('@').is_some_and(|(user, domain)| {
            allowed(user, "._%+-") && allowed(domain, ".-") && domain.contains('.')
        })
}

/// The seat ID for `email`: the existing seat with that label, else the email in seat-ID characters, so the
/// same account gets the same ID on every host.
fn seat_id(seats: &[Seat], email: &str) -> String {
    let email = email.to_lowercase();
    seats
        .iter()
        .find(|seat| seat.label.to_lowercase() == email)
        .map_or_else(
            || {
                email
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                            c
                        } else {
                            '-'
                        }
                    })
                    .take(64)
                    .collect()
            },
            |seat| seat.id.clone(),
        )
}

fn add_form(
    label: &str,
    local: bool,
    seats: &[Seat],
    platform: &str,
    isolated: bool,
    adding: Signal<bool>,
) -> Element {
    let box_view = column(10.0)
        .named("pool-add")
        .padding(14.0)
        .border(1.0)
        .border_color(theme().border)
        .radius(10.0)
        .child(
            row(8.0)
                .child(
                    text("Add account")
                        .text_size(13.0)
                        .font_weight(600)
                        .flex_grow(1.0),
                )
                .child(
                    button(ButtonVariant::Ghost, ButtonSize::Xs)
                        .child("Close")
                        .on_click(move |_| adding.set(false)),
                ),
        );
    if isolated {
        return box_view
            .child(text(
                "Adding accounts is disabled for a custom development socket.",
            ))
            .into_element();
    }
    let email = Signal::new(String::new());
    let email_input = input().model(email).placeholder("Account email");
    if local {
        let seats = seats.to_vec();
        let token = Signal::new(String::new());
        return box_view
            .child(
                text("Enter the Claude account's email and a setup token for it. Run claude setup-token in Terminal to create one.")
                    .text_size(13.0),
            )
            .child(email_input)
            .child(
                row(8.0)
                    .child(
                        div().flex_grow(1.0).min_width(0.0).child(
                            input()
                                .input_type(gui::InputType::Password)
                                .model(token)
                                .placeholder("OAuth setup token"),
                        ),
                    )
                    .child(
                        button(ButtonVariant::Default, ButtonSize::Sm)
                            .child("Add on this Mac")
                            .disabled(move || {
                                email.with(|v| v.trim().is_empty()) || token.with(|v| v.trim().is_empty())
                            })
                            .on_click(move |_| {
                                let address = email.with(|v| v.trim().to_owned());
                                if !valid_email(&address) {
                                    fail("Enter a valid email address.");
                                    return;
                                }
                                let mut value = String::new();
                                token.update(|v| value = std::mem::take(v));
                                let value = value.trim();
                                if value.chars().any(char::is_whitespace) || value.starts_with(['{', '[']) {
                                    fail("Enter one setup token, without spaces or JSON.");
                                    return;
                                }
                                match save_local(&seat_id(&seats, &address), Some(&address), value) {
                                    Ok(()) => adding.set(false),
                                    Err(_) => fail("Could not add the account. Check the local cove-host installation."),
                                }
                            }),
                    ),
            )
            .into_element();
    }
    let shell = match platform {
        "windows" => "PowerShell",
        "macos" => "Terminal",
        _ => {
            return box_view
                .child(text(
                    "Update cove-host on this machine to enable adding accounts.",
                ))
                .into_element();
        }
    };
    let windows = platform == "windows";
    let seats = seats.to_vec();
    let command = move || {
        let address = email.with(|v| v.trim().to_owned());
        valid_email(&address).then(|| {
            let id = seat_id(&seats, &address);
            if windows {
                format!(r#"& "$HOME\cove-bin\cove-host.exe" account add --email {address} -- {id}"#)
            } else {
                format!(r#""$HOME/cove-bin/cove-host" account add --email {address} -- {id}"#)
            }
        })
    };
    let copied = Signal::new(false);
    let shown = command.clone();
    box_view
        .child(
            text(format!(
                "Enter the account's email, then run the command on {} in {shell} and paste a setup token at the hidden prompt. To create one, run claude setup-token there first.",
                label
            ))
            .text_size(13.0),
        )
        .child(email_input)
        .child(
            div().font_family(FontFamily::GEIST_MONO).text_size(12.0).line_height(18.0).child(gui::text_bound(
                move || shown().unwrap_or_else(|| "Enter a valid email to see the command.".to_owned()),
            )),
        )
        .child(
            row(8.0).child(
                button(ButtonVariant::Outline, ButtonSize::Sm)
                    .child(gui::text_bound(move || {
                        if copied.get() { "Copied".to_owned() } else { format!("Copy {shell} command") }
                    }))
                    .on_click(move |_| match command() {
                        None => fail("Enter a valid email address."),
                        Some(c) => gui::clipboard::write(
                            c,
                            (),
                            gui::port(move |(wrote, ()): (gui::clipboard::Wrote, ())| match wrote {
                                Ok(()) => copied.set(true),
                                Err(_) => fail("Could not copy the add command."),
                            }),
                        ),
                    }),
            ),
        )
        .into_element()
}

/// Reuse the installed CLI's validation and private storage. Never place the token in argv or logs.
fn save_local(id: &str, email: Option<&str>, value: &str) -> std::io::Result<()> {
    use std::io::{Error, Write};
    use std::process::{Command, Stdio};
    let home = std::env::var_os("HOME").ok_or_else(|| Error::other("no home"))?;
    let mut args = vec!["account", "add"];
    if let Some(email) = email {
        args.extend(["--email", email]);
    }
    args.extend(["--", id]);
    let mut child = Command::new(std::path::PathBuf::from(home).join(".cargo/bin/cove-host"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .ok_or_else(|| Error::other("stdin unavailable"))
        .and_then(|mut pipe| writeln!(pipe, "{value}"));
    let result = child.wait()?;
    written?;
    if result.success() {
        Ok(())
    } else {
        Err(Error::other("save failed"))
    }
}

#[cfg(test)]
mod mock {
    use super::*;

    #[test]
    #[ignore = "development aid: writes a picture"]
    fn mock_add_account() {
        let component = || {
            gui::component::once::component(|| {
                let mut th = shadcn::Theme::default();
                th.scheme = shadcn::Scheme::Dark;
                shadcn::install(th, shadcn::VEGA);
                let adding = Signal::new(true);
                div()
                    .width(pct(100.0))
                    .height(pct(100.0))
                    .background(theme().background)
                    .text_color(theme().foreground)
                    .padding(32.0)
                    .child(
                        row(24.0)
                            .align_items(Align::Start)
                            .child(div().width(520.0).child(add_form(
                                "This Mac",
                                true,
                                &[],
                                "macos",
                                false,
                                adding,
                            )))
                            .child(div().width(520.0).child(add_form(
                                "macmini",
                                false,
                                &[],
                                "macos",
                                false,
                                adding,
                            ))),
                    )
            })
            .into_element()
        };
        let scenario = gui::app::Scenario::measuring(component, 1140, 320, 2.0).unwrap();
        let mut session = gui::devtools::Session::new(scenario).unwrap();
        session.run("click 835,167").unwrap();
        session.run("type alice@example.com").unwrap();
        session.run("click 150,130").unwrap();
        session.run("type alice@example.com").unwrap();
        session
            .run("screenshot target/mock-add-account.png")
            .unwrap();
    }
}
