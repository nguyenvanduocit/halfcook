//! Settings, in the main area: the hosts (on this Mac, added with a connect link, and found on the tailnet) and
//! this Mac's Tailscale node.
use gui::component::{dynamic_view, show};
use gui::events::{Key, KeyEvent, NamedKey};
use gui::prelude::*;
use gui::{Color, Div, Element, Icon, div, icon, text, text_bound};
use shadcn::{ButtonSize, ButtonVariant, button, input, theme};

use crate::app::{
    AMBER, App, GREEN, HostView, State, column, dot, fail, host_label, open_url, row, send,
};
use crate::net::{Cmd, SignIn};
use crate::present;

pub(crate) fn settings(app: App) -> Element {
    let s = app.s;
    let page = gui::Signal::new(None::<String>);
    div()
        .named("settings")
        .size(pct(100.0))
        .overflow_y(Overflow::Scroll)
        .on_key_down(move |e: &KeyEvent| {
            let esc = matches!(e.key, Key::Named(NamedKey::Escape));
            if esc {
                if page.get_untracked().is_some() { page.set(None); } else { s.settings_open.set(false); }
            }
            esc
        })
        .child(
            row(0.0).justify_content(Justify::Center).align_items(Align::Start).child(
                column(28.0)
                    .width(pct(100.0))
                    .max_width(680.0)
                    .padding_x(28.0)
                    .padding_top(28.0)
                    .padding_bottom(48.0)
                    .child(dynamic_view(move || page.get(), move |current| {
                        if let Some(host) = current {
                            return host_page(&app, host, page);
                        }
                        column(28.0)
                            .child(row(10.0)
                                .child(button(ButtonVariant::Ghost, ButtonSize::Sm)
                                    .icon_start(icon(Icon::ArrowLeft).size(14.0))
                                    .child("Back")
                                    .on_click(move |_| s.settings_open.set(false)))
                                .child(text("Settings").text_size(22.0).font_weight(600)))
                            .child(section(
                                "Hosts",
                                "Choose a host to view its connection, projects and Account Pool.",
                                column(12.0).child(dynamic_view(
                                    move || (s.hosts.get(), s.unreached.get()),
                                    move |(hosts, unreached)| host_rows(hosts, unreached, page),
                                )),
                            ))
                            .child(section(
                                "Connect with a link",
                                "Reach a host without Tailscale, through its address on your network. Run cove-host token add on the host and paste the link it prints.",
                                connect_link(&app),
                            ))
                            .child(section("Tailscale", "This Mac's own node on your tailnet, which reaches the other hosts.", tailscale(s)))
                            .into_element()
                    })),
            ),
        )
        .into_element()
}

fn host_page(app: &App, host: &str, page: gui::Signal<Option<String>>) -> Element {
    let s = app.s;
    let name = host.to_owned();
    let label = host_label(s, host);
    column(20.0)
        .named("host-settings")
        .child(
            row(8.0).child(
                button(ButtonVariant::Ghost, ButtonSize::Sm)
                    .icon_start(icon(Icon::ArrowLeft).size(14.0))
                    .child("All hosts")
                    .on_click(move |_| page.set(None)),
            ),
        )
        .child(
            column(6.0)
                .child(text(label).text_size(22.0).font_weight(600))
                .child(
                    text_bound(move || {
                        s.hosts.with(|hs| {
                            let Some(h) = hs.iter().find(|h| h.name == name && h.up) else {
                                return "Disconnected".to_owned();
                            };
                            let os = match h.platform.as_str() {
                                "macos" => "macOS",
                                "windows" => "Windows",
                                _ => "Cove host",
                            };
                            let sessions: usize = h
                                .projects
                                .iter()
                                .flat_map(|p| &p.sessions)
                                .filter(|x| x.parent.is_none())
                                .count();
                            let project_unit = if h.projects.len() == 1 {
                                "project"
                            } else {
                                "projects"
                            };
                            let session_unit = if sessions == 1 { "session" } else { "sessions" };
                            format!(
                                "Connected · {os} · {} {project_unit} · {sessions} {session_unit}",
                                h.projects.len()
                            )
                        })
                    })
                    .text_size(13.0)
                    .text_color(theme().muted_foreground),
                ),
        )
        .child(models(app, host))
        .child(restarts(app, host))
        .child(crate::account_pool::panel(app.clone(), host.to_owned()))
        .into_element()
}

/// How many models the host offers, when it last asked Claude Code, and a button to ask again.
fn models(app: &App, host: &str) -> Element {
    let (s, a, name) = (app.s, app.clone(), host.to_owned());
    dynamic_view(
        move || {
            let models = s.hosts.with(|hs| {
                hs.iter().find(|h| h.name == name && h.up).and_then(|h| {
                    h.models
                        .as_ref()
                        .map(|m| (m.models.len(), m.checked_at.clone(), h.scanning))
                })
            });
            (name.clone(), models, s.now.get())
        },
        move |(host, models, now)| {
            let Some((count, checked_at, scanning)) = models.clone() else {
                return div().into_element();
            };
            let checked = match checked_at.as_deref().map(|at| present::ago(at, *now)) {
                _ if scanning => "Checking…".to_owned(),
                Some(ago) if ago == "now" => "Checked just now".to_owned(),
                Some(ago) if !ago.is_empty() => format!("Checked {ago} ago"),
                _ => "Not checked".to_owned(),
            };
            let (a, host) = (a.clone(), host.clone());
            row(8.0)
                .named("host-models")
                .child(
                    text("Models")
                        .text_size(16.0)
                        .font_weight(600)
                        .flex_grow(1.0),
                )
                .child(
                    text(format!("{count} · {checked}"))
                        .text_size(13.0)
                        .text_color(theme().muted_foreground),
                )
                .child(
                    button(ButtonVariant::Ghost, ButtonSize::IconSm)
                        .named("scan-models")
                        .aria_label("Scan models")
                        .child(icon(Icon::RefreshCw).size(14.0))
                        .disabled(scanning)
                        .on_click(move |_| {
                            a.s.hosts.update(|hs| {
                                if let Some(h) = hs.iter_mut().find(|h| h.name == host) {
                                    h.scanning = true;
                                }
                            });
                            send(&a, Cmd::ScanModels { host: host.clone() });
                        }),
                )
                .into_element()
        },
    )
    .into_element()
}

/// Whether a restart of the host keeps its Claude Code processes and its terminals' shells running; nothing from a
/// host older than settings.
fn restarts(app: &App, host: &str) -> Element {
    let (s, a, name) = (app.s, app.clone(), host.to_owned());
    dynamic_view(
        move || {
            s.hosts.with(|hs| {
                hs.iter()
                    .find(|h| h.name == name && h.up)
                    .and_then(|h| h.settings)
                    .map(|settings| (name.clone(), settings))
            })
        },
        move |shown| {
            let Some((host, settings)) = shown.clone() else {
                return div().into_element();
            };
            let (a_claude, a_terminals) = (a.clone(), a.clone());
            let (host_claude, host_terminals) = (host.clone(), host);
            column(16.0)
                .child(
                    row(16.0)
                        .named("host-restarts")
                        .child(
                            column(4.0)
                                .flex_grow(1.0)
                                .flex_shrink(1.0)
                                .min_width(0.0)
                                .child(
                                    text("Keep Claude running when the host restarts")
                                        .text_size(16.0)
                                        .font_weight(600),
                                )
                                .child(
                                    text("A restart (a new install, Restart host) takes the running Claude Code processes over, so their turns go on. Off, a restart ends them and each conversation resumes on its next prompt.")
                                        .text_size(13.0)
                                        .text_color(theme().muted_foreground),
                                ),
                        )
                        .child(
                            div().named("keep-claude-on-restart").child(
                                shadcn::switch()
                                    .checked(settings.keep_claude_on_restart)
                                    .on_change(move |on: bool| {
                                        send(
                                            &a_claude,
                                            Cmd::SetHostSettings {
                                                host: host_claude.clone(),
                                                settings: cove_proto::HostSettings {
                                                    keep_claude_on_restart: on,
                                                    ..settings
                                                },
                                            },
                                        );
                                    }),
                            ),
                        ),
                )
                .child(
                    row(16.0)
                        .child(
                            column(4.0)
                                .flex_grow(1.0)
                                .flex_shrink(1.0)
                                .min_width(0.0)
                                .child(
                                    text("Keep terminals running when the host restarts")
                                        .text_size(16.0)
                                        .font_weight(600),
                                )
                                .child(
                                    text("A restart (a new install, Restart host) takes the running shells over, so programs in them go on. Off, a restart ends them.")
                                        .text_size(13.0)
                                        .text_color(theme().muted_foreground),
                                ),
                        )
                        .child(
                            div().named("keep-terminals-on-restart").child(
                                shadcn::switch()
                                    .checked(settings.keep_terminals_on_restart)
                                    .on_change(move |on: bool| {
                                        send(
                                            &a_terminals,
                                            Cmd::SetHostSettings {
                                                host: host_terminals.clone(),
                                                settings: cove_proto::HostSettings {
                                                    keep_terminals_on_restart: on,
                                                    ..settings
                                                },
                                            },
                                        );
                                    }),
                            ),
                        ),
                )
                .into_element()
        },
    )
    .into_element()
}

fn section(title: &str, about: &str, body: Div) -> Div {
    column(12.0)
        .child(
            column(4.0)
                .child(text(title.to_owned()).text_size(16.0).font_weight(600))
                .child(
                    text(about.to_owned())
                        .text_size(13.0)
                        .text_color(theme().muted_foreground),
                ),
        )
        .child(body)
}

/// A field for a `cove://connect?…` link; a valid one is kept and its host reached.
fn connect_link(app: &App) -> Div {
    let link = gui::Signal::new(String::new());
    let app = app.clone();
    row(8.0)
        .child(
            div().flex_grow(1.0).min_width(0.0).child(
                input()
                    .input_type(gui::InputType::Password)
                    .model(link)
                    .placeholder("cove://connect?url=…&token=…"),
            ),
        )
        .child(
            button(ButtonVariant::Default, ButtonSize::Sm)
                .child("Connect")
                .disabled(move || link.with(|v| v.trim().is_empty()))
                .on_click(
                    move |_| match link.with(|v| v.parse::<cove_net::DirectRoute>()) {
                        Ok(route) => {
                            link.set(String::new());
                            send(&app, Cmd::AddDirect { route });
                        }
                        Err(e) => fail(format!("Not a connect link: {e}")),
                    },
                ),
        )
}

fn host_rows(
    hosts: &[HostView],
    unreached: &[(String, String)],
    page: gui::Signal<Option<String>>,
) -> Element {
    let t = theme();
    let mut list = column(0.0)
        .radius(10.0)
        .border(1.0)
        .border_color(t.border)
        .overflow(Overflow::Hidden);
    let reached = hosts
        .iter()
        .map(|h| (Some(h.name.clone()), h.label.clone(), h.up, h.local));
    let waiting = unreached
        .iter()
        .map(|(_, label)| (None, label.clone(), false, label == crate::net::THIS_MAC));
    for (i, (key, label, up, local)) in reached.chain(waiting).enumerate() {
        let how = if local {
            "on this Mac"
        } else {
            "on another machine"
        };
        list = list.child(
            row(12.0)
                .named("settings-host")
                .padding_x(16.0)
                .padding_y(12.0)
                .when(i > 0, |r| r.border_top(1.0).border_color(t.border))
                .child(dot(
                    if up {
                        Color::hex(GREEN)
                    } else {
                        t.muted_foreground.opacity(0.5)
                    },
                    8.0,
                ))
                .child(
                    column(2.0)
                        .flex_grow(1.0)
                        .min_width(0.0)
                        .child(text(label).font_weight(500).truncate(true))
                        .child(
                            text(format!(
                                "{} · {how}",
                                if up { "connected" } else { "not connected" }
                            ))
                            .text_size(12.0)
                            .text_color(t.muted_foreground)
                            .truncate(true),
                        ),
                )
                .when_some(key, |r, target| {
                    r.child(
                        button(ButtonVariant::Outline, ButtonSize::Sm)
                            .named("manage-host")
                            .child("Manage")
                            .on_click(move |_| page.set(Some(target.clone()))),
                    )
                }),
        );
    }
    list.into_element()
}

fn tailscale(s: State) -> Div {
    let t = theme();
    let state = s.sign_in;
    column(10.0)
        .padding(16.0)
        .radius(10.0)
        .border(1.0)
        .border_color(t.border)
        .child(
            row(8.0)
                .child(
                    text("Node")
                        .text_size(13.0)
                        .text_color(t.muted_foreground)
                        .width(80.0),
                )
                .child(
                    text_bound(move || node_name(&state.get()))
                        .text_size(13.0)
                        .font_weight(500),
                ),
        )
        .child(
            row(8.0)
                .child(
                    text("Status")
                        .text_size(13.0)
                        .text_color(t.muted_foreground)
                        .width(80.0),
                )
                .child(sign_in_line(s)),
        )
        .child(show(
            move || matches!(state.get(), SignIn::NeedsLogin { .. }),
            move || row(0.0).child(sign_in_button(s)),
        ))
}

fn node_name(st: &SignIn) -> String {
    match st {
        SignIn::Starting(n) | SignIn::Authorized(n) | SignIn::NeedsLogin { node: n, .. }
            if !n.is_empty() =>
        {
            n.clone()
        }
        SignIn::Local => "none (COVE_HOST_SOCKET)".to_owned(),
        _ => "—".to_owned(),
    }
}

/// Whether the sign-in needs the user: not signed in, or failed.
pub(crate) fn needs_attention(st: &SignIn) -> bool {
    matches!(st, SignIn::NeedsLogin { .. } | SignIn::Failed(_))
}

/// The sign-in state as a dot and a line.
pub(crate) fn sign_in_line(s: State) -> Div {
    let state = s.sign_in;
    row(8.0)
        .min_width(0.0)
        .child(dynamic_view(
            move || state.get(),
            |st: &SignIn| {
                let c = match st {
                    SignIn::Authorized(_) | SignIn::Local => Color::hex(GREEN),
                    SignIn::NeedsLogin { .. } | SignIn::Failed(_) => Color::hex(AMBER),
                    SignIn::Starting(_) => theme().muted_foreground.opacity(0.6),
                };
                dot(c, 6.0).into_element()
            },
        ))
        .child(
            text_bound(move || match state.get() {
                SignIn::Local => "Off: a local host through COVE_HOST_SOCKET".to_owned(),
                SignIn::Authorized(_) => "Signed in".to_owned(),
                SignIn::Starting(_) => "Starting…".to_owned(),
                SignIn::NeedsLogin { node, .. } => format!("{node} is not signed in"),
                SignIn::Failed(e) => format!("Tailscale: {e}"),
            })
            .text_size(13.0)
            .text_color(theme().muted_foreground)
            .truncate(true)
            .min_width(0.0),
        )
}

/// Opens Tailscale's sign-in page for this Mac's node.
pub(crate) fn sign_in_button(s: State) -> shadcn::Button {
    let state = s.sign_in;
    button(ButtonVariant::Outline, ButtonSize::Sm)
        .child("Sign in to Tailscale")
        .on_click(move |_| {
            if let SignIn::NeedsLogin { url, .. } = state.get_untracked() {
                open_url(&url);
            }
        })
}
