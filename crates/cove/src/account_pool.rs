//! Settings for pool membership. Only the host handles credentials.
use std::collections::{BTreeMap, BTreeSet};

use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Color, Div, Element, Signal, div, text};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use shadcn::{ButtonSize, ButtonVariant, button, input, theme};

use crate::app::{AMBER, GREEN, State, column, dot, fail, row};
use crate::hosts::THIS_MAC;
use crate::present::host_label;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Seat {
    id: String,
    label: String,
    status: String,
    configured: bool,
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
            let load = matching.and_then(|name| counts.get(&format!("{:x}", Sha256::digest(format!("{name}\0{id}")))));
            let status = match load {
                Some(0) => "Configured".to_owned(),
                Some(n) => format!("In use · {n}"),
                None if matching.is_some() => "Needs setup".to_owned(),
                None => "Status unavailable".to_owned(),
            };
            Seat {
                id,
                label,
                status,
                configured: load.is_some(),
            }
        })
        .collect();
    rows.sort_by(|a, b| (&a.label, &a.id).cmp(&(&b.label, &b.id)));
    rows
}

pub(crate) fn panel(s: State) -> Div {
    let pool_host = Signal::new(THIS_MAC.to_owned());
    let query = Signal::new(String::new());
    let selected = Signal::new(None::<(String, String)>);
    let t = theme();
    column(12.0)
        .named("account-pool")
        .child(text("Account Pool").text_size(16.0).font_weight(600))
        .child(
            text("Hosts share seat IDs and workload. Sign in separately on each host to use an account.")
                .text_size(13.0)
                .text_color(t.muted_foreground),
        )
        .child(dynamic_view(
            move || {
                (
                    s.hosts.with(|hs| {
                        hs.iter()
                            .filter(|h| h.name == THIS_MAC || !h.pool.is_empty())
                            .map(|h| h.name.clone())
                            .collect::<Vec<_>>()
                    }),
                    pool_host.get(),
                )
            },
            move |(hosts, active)| {
                let mut tabs = row(6.0).overflow_x(Overflow::Scroll);
                for host in hosts {
                    let name = host.clone();
                    let style = if host == active {
                        ButtonVariant::Default
                    } else {
                        ButtonVariant::Outline
                    };
                    tabs = tabs.child(button(style, ButtonSize::Sm).child(host_label(host).to_owned()).on_click(
                        move |_| {
                            selected.set(None);
                            pool_host.set(name.clone());
                        },
                    ));
                }
                tabs.into_element()
            },
        ))
        .child(input().model(query).placeholder("Search email or seat ID"))
        .child(dynamic_view(
            move || {
                let host = pool_host.get();
                let pool = s.hosts.with(|hs| {
                    hs.iter()
                        .find(|h| h.name == host && h.up)
                        .map(|h| (h.pool.clone(), h.accounts.clone()))
                });
                (host, pool, query.get(), selected.get())
            },
            move |(host, pool, q, active)| {
                let Some((summary, seats)) = pool else {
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
                    && seats.iter().any(|x| x.id == *id)
                {
                    body = body.child(setup(host, id, selected));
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
                            .child(dot(Color::hex(if seat.configured { GREEN } else { AMBER }), 7.0))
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

fn setup(host: &str, id: &str, selected: Signal<Option<(String, String)>>) -> Element {
    let local = host == THIS_MAC;
    let id = id.to_owned();
    let copied = Signal::new(false);
    let command = if local {
        format!("claude setup-token && \"$HOME/.cargo/bin/cove-host\" account add -- {id}")
    } else {
        format!(
            "claude setup-token\nif ($LASTEXITCODE -eq 0) {{ & \"$HOME\\cove-bin\\cove-host.exe\" account add -- {id} }}"
        )
    };
    let launch = command.clone();
    let shell = if local { "Terminal" } else { "PowerShell" };
    column(8.0).padding(12.0).border(1.0).border_color(theme().border).radius(10.0)
        .child(row(8.0).child(text(format!("Set up {id}")).text_size(13.0).font_weight(600).flex_grow(1.0).truncate(true))
            .child(button(ButtonVariant::Ghost,ButtonSize::Xs).child("Close").on_click(move |_|selected.set(None))))
        .child(text(format!("Run the setup command in {shell} on {}. Sign in with Claude, then paste the new setup token at the host prompt. This list refreshes automatically.",host_label(host))).text_size(13.0))
        .child(row(8.0).when(local, |r| r.child(button(ButtonVariant::Default,ButtonSize::Sm)
            .child("Open Terminal")
            .on_click(move |_| {
                if open_terminal(&launch).is_err() {
                    fail("Could not open Terminal. Copy the command and run it manually.");
                }
            }))).child(button(ButtonVariant::Outline,ButtonSize::Sm)
            .child(gui::text_bound(move || if copied.get(){"Copied".to_owned()}else{format!("Copy {shell} command")}))
            .on_click(move |_|{
                match arboard::Clipboard::new().and_then(|mut c| c.set_text(command.clone())) {
                    Ok(())=>copied.set(true),
                    Err(_)=>fail("Could not copy setup command."),
                }
            })))
        .into_element()
}

// A user click opens an ordinary interactive Claude login. No credential is returned to the app.
fn open_terminal(command: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = crate::hosts::state_dir().join("setup");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("sign-in-{}.command", std::process::id()));
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    let mut script = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&path)?;
    writeln!(
        script,
        r#"#!/bin/zsh -l
/bin/rm -f -- "$0"
export PATH="$HOME/.local/bin:/opt/homebrew/bin:$PATH"
{command}"#
    )?;
    drop(script);
    let status = std::process::Command::new("/usr/bin/open")
        .args(["-a", "Terminal"])
        .arg(&path)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("Terminal could not open"))
    }
}
