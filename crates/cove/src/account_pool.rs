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
use crate::hosts::THIS_MAC;
use crate::net::Cmd;
use crate::present::host_label;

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
    host: &str,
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
    if host == THIS_MAC {
        ids.extend(roster.seats.keys().cloned());
    }
    let mut rows: Vec<_> = ids
        .into_iter()
        .filter(|id| valid(id))
        .map(|id| {
            let label = if host == THIS_MAC || matching.is_some() {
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
    let query = Signal::new(String::new());
    let selected = Signal::new(None::<(String, String)>);
    let t = theme();
    column(12.0)
        .named("account-pool")
        .child(
            row(8.0)
                .child(text("Account Pool").text_size(16.0).font_weight(600).flex_grow(1.0))
                .child(
                    button(ButtonVariant::Outline, ButtonSize::Xs)
                        .child("Sync accounts")
                        .on_click(move |_| send(&app, Cmd::SyncAccounts)),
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
                        .map(|h| (h.pool.clone(), h.accounts.clone(), h.platform.clone()))
                });
                (host, pool, query.get(), selected.get())
            },
            move |(host, pool, q, active)| {
                let Some((summary, seats, platform)) = pool else {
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
                    body = body.child(setup(host, seat, platform, isolated, selected));
                }
                let mut list = column(0.0)
                    .max_height(312.0)
                    .overflow_y(Overflow::Scroll)
                    .border(1.0)
                    .border_color(theme().border)
                    .radius(10.0);
                for (i, seat) in filtered.into_iter().enumerate() {
                    let key = (host.clone(), seat.id.clone());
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
                            ),
                    );
                }
                body.child(list).into_element()
            },
        ))
}

fn setup(
    host: &str,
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
    if host == THIS_MAC {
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
                                match save_local(&id, value.trim()) {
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
            .child(text(format!("On {}, run this command in {shell}. Paste the OAuth setup token at the hidden prompt. To create one, run claude setup-token first.",host_label(host))).text_size(13.0))
            .child(crate::app::mono(command.clone()))
            .child(row(8.0).child(button(ButtonVariant::Outline,ButtonSize::Sm)
                .child(gui::text_bound(move ||if copied.get(){"Copied".to_owned()}else{format!("Copy {shell} command")}))
                .on_click(move |_|match arboard::Clipboard::new().and_then(|mut c|c.set_text(command.clone())){
                    Ok(())=>copied.set(true),
                    Err(_)=>fail("Could not copy the setup command."),
                })));
    }
    box_view.into_element()
}

/// Reuse the installed CLI's validation and private storage. Never place input in argv or logs.
fn save_local(id: &str, value: &str) -> std::io::Result<()> {
    use std::io::{Error, Write};
    use std::process::{Command, Stdio};
    let home = std::env::var_os("HOME").ok_or_else(|| Error::other("no home"))?;
    let mut child = Command::new(std::path::PathBuf::from(home).join(".cargo/bin/cove-host"))
        .args(["account", "add", "--", id])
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
