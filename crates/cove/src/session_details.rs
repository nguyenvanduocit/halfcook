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

pub(crate) fn session_details(app: App, pane: Pane) -> Element {
    let (s, p) = (app.s, pane);
    let t = theme();
    column(0.0)
        .named("session-details")
        .width(pct(100.0))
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

#[cfg(test)]
mod mock {
    use gui::component::dynamic_view;
    use gui::prelude::*;
    use gui::{Color, Element, Icon, Signal, div, icon, text};
    use shadcn::{
        ButtonSize, ButtonVariant, MenuItem, button, dropdown_menu, dropdown_menu_content,
        dropdown_menu_item, dropdown_menu_shortcut, dropdown_menu_trigger, progress, theme,
    };

    use crate::app::{AMBER, BLUE, column, dot, row};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Tab {
        Details,
        Context,
        Tasks,
        Agent,
    }

    fn tab_pill(cur: Signal<Tab>, me: Tab, ic: Icon, label: &str, name: &'static str) -> Element {
        let t = theme();
        let label = label.to_owned();
        div().named(name).child(dynamic_view(
            move || cur.get() == me,
            move |on: &bool| {
                let on = *on;
                row(6.0)
                    .padding_x(8.0)
                    .height(28.0)
                    .radius(8.0)
                    .border(1.0)
                    .border_color(if on { t.border } else { Color::TRANSPARENT })
                    .background(if on { t.muted } else { Color::TRANSPARENT })
                    .cursor(Cursor::Pointer)
                    .on_click(move |_| cur.set(me))
                    .child(icon(ic).size(14.0).text_color(if on { t.foreground } else { t.muted_foreground }))
                    .flex_shrink(0.0)
                    .child(
                        text(label.clone())
                            .max_width(140.0)
                            .truncate(true)
                            .text_size(12.0)
                            .font_weight(500)
                            .nowrap(true)
                            .text_color(if on { t.foreground } else { t.muted_foreground }),
                    )
                    .child(icon(Icon::X).size(12.0).text_color(t.muted_foreground))
                    .into_element()
            },
        ))
        .into_element()
    }

    fn add_menu() -> Element {
        let t = theme();
        let item = |id: &str, ic: Icon, keys: &str| {
            dropdown_menu_item(id, MenuItem::default())
                .on_select(|_| ())
                .child(icon(ic).size(14.0).text_color(t.muted_foreground))
                .child(id.to_owned())
                .child(dropdown_menu_shortcut(keys))
        };
        dropdown_menu()
            .child(dropdown_menu_trigger(
                button(ButtonVariant::Ghost, ButtonSize::IconSm)
                    .named("side-add")
                    .child(icon(Icon::Plus).size(14.0)),
            ))
            .child(
                dropdown_menu_content()
                    .width(220.0)
                    .child(item("Details", Icon::Info, "⌥⌘1"))
                    .child(item("Context", Icon::PieChart, "⌥⌘2"))
                    .child(item("Background tasks", Icon::Layers, "⌥⌘3")),
            )
            .into_element()
    }

    fn label(s: &str) -> Element {
        text(s.to_owned())
            .text_size(11.0)
            .font_weight(500)
            .text_color(theme().muted_foreground)
            .into_element()
    }

    fn kv(k: &str, v: &str) -> Element {
        row(8.0)
            .child(text(k.to_owned()).text_size(12.0).text_color(theme().muted_foreground).flex_grow(1.0))
            .child(text(v.to_owned()).text_size(12.0))
            .into_element()
    }

    fn field(k: &str, v: impl IntoElement) -> Element {
        column(4.0).child(label(k)).child(div().text_size(12.0).child(v)).into_element()
    }

    fn details() -> Element {
        column(16.0)
            .child(field(
                "Status",
                row(6.0).child(dot(Color::hex(BLUE), 6.0)).child(text("Running").font_weight(500).text_color(Color::hex(BLUE))),
            ))
            .child(field("Host", text("This Mac")))
            .child(field("Folder", text("/Users/me/projects/poe2")))
            .child(field("Account", text("work@example.com")))
            .child(field("Rate limited until", text("14:20").text_color(Color::hex(AMBER))))
            .into_element()
    }

    fn context() -> Element {
        let t = theme();
        let cat = |c: u32, name: &str, tok: &str| {
            row(8.0)
                .child(dot(Color::hex(c), 8.0))
                .child(text(name.to_owned()).text_size(12.0).flex_grow(1.0))
                .child(text(tok.to_owned()).text_size(12.0).text_color(t.muted_foreground))
                .into_element()
        };
        let mcp = |name: &str, ok: bool, n: &str| {
            row(8.0)
                .child(dot(Color::hex(if ok { 0x4ADE80 } else { 0xF87171 }), 6.0))
                .child(text(name.to_owned()).text_size(12.0).flex_grow(1.0))
                .child(text(n.to_owned()).text_size(12.0).text_color(t.muted_foreground))
                .into_element()
        };
        column(20.0)
            .child(
                column(8.0)
                    .child(label("Context window"))
                    .child(
                        row(8.0)
                            .child(text("84.2k / 200k tokens").text_size(13.0).font_weight(600).flex_grow(1.0))
                            .child(text("42%").text_size(12.0).text_color(t.muted_foreground)),
                    )
                    .child(progress(42.0))
                    .child(cat(0x9CA3AF, "System prompt", "3.1k"))
                    .child(cat(0x60A5FA, "System tools", "14.8k"))
                    .child(cat(0xA78BFA, "MCP tools", "9.6k"))
                    .child(cat(0xFBBF24, "Memory files", "2.4k"))
                    .child(cat(0x34D399, "Messages", "54.3k"))
                    .child(cat(0x3F3F46, "Free space", "115.8k")),
            )
            .child(
                column(8.0)
                    .child(label("Session"))
                    .child(kv("Model", "Opus 5.5"))
                    .child(kv("Permission mode", "Auto"))
                    .child(kv("Branch", "main"))
                    .child(kv("Cost", "$3.42"))
                    .child(kv("Turns", "18")),
            )
            .child(
                column(8.0)
                    .child(label("MCP servers"))
                    .child(mcp("cove", true, "19 tools"))
                    .child(mcp("paseo", true, "42 tools"))
                    .child(mcp("figma", false, "failed")),
            )
            .child(
                column(8.0)
                    .child(label("Process"))
                    .child(kv("Claude Code", "2.3.1 · pid 48211"))
                    .child(kv("Started", "10:02, 1h 14m ago"))
                    .child(
                        row(8.0)
                            .child(button(ButtonVariant::Outline, ButtonSize::Sm).child("Interrupt"))
                            .child(button(ButtonVariant::Outline, ButtonSize::Sm).child("Restart CLI")),
                    ),
            )
            .into_element()
    }

    fn task_card(running: bool, desc: &str, agent: bool, dur: &str) -> Element {
        let t = theme();
        row(8.0)
            .padding_x(12.0)
            .height(40.0)
            .radius(10.0)
            .background(t.muted)
            .cursor(Cursor::Pointer)
            .child(if running { dot(Color::hex(BLUE), 6.0).into_element() } else { Element::Empty })
            .child(icon(if agent { Icon::Bot } else { Icon::Terminal }).size(14.0).text_color(t.muted_foreground))
            .child(text(desc.to_owned()).text_size(12.0).truncate(true).min_width(0.0).flex_grow(1.0))
            .child(icon(if agent { Icon::ArrowRight } else { Icon::ChevronRight }).size(12.0).text_color(t.muted_foreground))
            .child(text(dur.to_owned()).text_size(12.0).text_color(t.muted_foreground).nowrap(true))
            .into_element()
    }

    fn group(title: &str, n: usize) -> Element {
        let t = theme();
        row(4.0)
            .child(text(format!("{title} {n}")).text_size(12.0).font_weight(500).text_color(t.muted_foreground))
            .child(icon(Icon::ChevronDown).size(12.0).text_color(t.muted_foreground))
            .into_element()
    }

    fn tasks() -> Element {
        column(8.0)
            .child(group("Running", 2))
            .child(task_card(true, "Verify POE2 passive respec", true, "1m 12s"))
            .child(task_card(true, "scripts/cargo nextest run --workspace", false, "38s"))
            .child(div().height(8.0))
            .child(group("Finished", 4))
            .child(task_card(false, "Fix cove UI bugs 1-3", true, "4m 02s"))
            .child(task_card(false, "mkdir -p /tmp/claude-0/scratchpad/pw && cd /tmp/claude-0", false, "1m 09s"))
            .child(task_card(false, "sleep 20; cd /home/user/poe2 && .claude/skills/pob/scripts/run.sh", false, "21s"))
            .child(task_card(false, "apt-get install -y luarocks >/dev/null 2>&1", false, "31s"))
            .into_element()
    }

    fn agent() -> Element {
        let t = theme();
        column(12.0)
            .child(
                row(8.0)
                    .child(dot(Color::hex(BLUE), 6.0))
                    .child(text("Running").text_size(12.0).text_color(Color::hex(BLUE)))
                    .child(text("· Haiku 5.5").text_size(12.0).text_color(t.muted_foreground)),
            )
            .child(
                div().padding(12.0).radius(12.0).background(t.card).child(
                    text("Verify the POE2 passive respec cost at level 60 against poe2wiki.net and report a confidence per claim.").text_size(12.0),
                ),
            )
            .child(text("Ran  curl -s https://poe2wiki.net/…  ›").text_size(12.0).text_color(t.muted_foreground))
            .child(text("The wiki blocks this environment; checking the repo's cached guides instead.").text_size(12.0))
            .child(text("(the agent's chat, as the agent pane draws it today, without its Back header)").text_size(11.0).text_color(t.muted_foreground))
            .into_element()
    }

    fn panel() -> Element {
        let t = theme();
        let cur = Signal::new(Tab::Tasks);
        let tabs = row(4.0)
            .flex_grow(1.0)
            .min_width(0.0)
            .overflow_x(Overflow::Scroll)
            .child(tab_pill(cur, Tab::Details, Icon::Info, "Details", "tab-details"))
            .child(tab_pill(cur, Tab::Context, Icon::PieChart, "Context", "tab-context"))
            .child(tab_pill(cur, Tab::Tasks, Icon::Layers, "Background tasks", "tab-tasks"))
            .child(tab_pill(cur, Tab::Agent, Icon::Bot, "Verify POE2 passive respec", "tab-agent"));
        let strip = row(4.0)
            .min_height(44.0)
            .padding_x(8.0)
            .border_bottom(1.0)
            .border_color(t.sidebar_border)
            .child(tabs)
            .child(add_menu())
            .child(button(ButtonVariant::Ghost, ButtonSize::IconSm).child(icon(Icon::X).size(14.0)));
        column(0.0)
            .width(pct(100.0))
            .height(pct(100.0))
            .background(t.sidebar)
            .border_left(1.0)
            .border_color(t.sidebar_border)
            .child(strip)
            .child(
                div().flex_grow(1.0).min_height(0.0).overflow_y(Overflow::Scroll).padding(16.0).child(dynamic_view(
                    move || cur.get(),
                    |tab: &Tab| match tab {
                        Tab::Details => details(),
                        Tab::Context => context(),
                        Tab::Tasks => tasks(),
                        Tab::Agent => agent(),
                    },
                )),
            )
            .into_element()
    }

    #[test]
    #[ignore = "development aid: writes a picture"]
    fn mock_side_tabs() {
        let component = || {
            gui::component::once::component(|| {
                shadcn::install(crate::app::cove_theme(), shadcn::VEGA);
                div().width(pct(100.0)).height(pct(100.0)).background(theme().background).text_color(theme().foreground).child(panel())
            })
            .into_element()
        };
        let scenario = gui::app::Scenario::measuring(component, 560, 760, 2.0).unwrap();
        let mut session = gui::devtools::Session::new(scenario).unwrap();
        println!("{}", session.run("screenshot target/mock-side-tasks.png").unwrap());
        println!("{}", session.run("click #tab-context").unwrap());
        println!("{}", session.run("screenshot target/mock-side-context.png").unwrap());
        println!("{}", session.run("click #tab-details").unwrap());
        println!("{}", session.run("screenshot target/mock-side-details.png").unwrap());
        println!("{}", session.run("click #side-add").unwrap());
        println!("{}", session.run("screenshot target/mock-side-menu.png").unwrap());
    }
}
