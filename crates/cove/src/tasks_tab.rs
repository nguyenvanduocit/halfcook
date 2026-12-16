//! The Background tasks tab of a session's side panel: the tasks running now, then the background agents and
//! shells the loaded history launched that have ended. An agent's card opens its tab.
use std::time::Duration;

use cove_proto::TaskInfo;
use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Color, Element, Icon, Signal, icon, text};
use serde_json::Value;
use shadcn::theme;

use crate::app::{BLUE, Pane, column, dot, now_unix, row};
use crate::present;
use crate::side_tabs::open_agent;
use crate::view::{Item, is_agent};

/// A background task as its card shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Card {
    pub(crate) description: String,
    /// The `Agent`/`Task` call that launched it, for an agent whose tab can open.
    pub(crate) agent: Option<String>,
    /// When it started, in unix seconds; `None` when the history has no time for it.
    pub(crate) started: Option<i64>,
}

/// The cards of the tasks running now, in the host's order.
pub(crate) fn running_cards(items: &[Item], running: &[TaskInfo]) -> Vec<Card> {
    running
        .iter()
        .map(|task| Card {
            description: task.description.clone(),
            agent: task.tool_use_id.clone().filter(|_| task.kind.holds_turn()),
            started: task
                .tool_use_id
                .as_deref()
                .and_then(|id| started_at(items, id)),
        })
        .collect()
}

/// The background agents and shells the history launched that no longer run, newest first.
pub(crate) fn finished_cards(items: &[Item], running: &[TaskInfo]) -> Vec<Card> {
    let runs = |id: &str| running.iter().any(|t| t.tool_use_id.as_deref() == Some(id));
    items
        .iter()
        .rev()
        .filter_map(|item| match item {
            Item::Tool {
                id,
                name,
                input,
                result,
                at,
                ..
            } if (in_background(input) || launched_async(result.as_ref())) && !runs(id) => {
                let agent = is_agent(name);
                (agent || name == "Bash").then(|| Card {
                    description: present::tool_summary(name, input),
                    agent: agent.then(|| id.clone()),
                    started: *at,
                })
            }
            _ => None,
        })
        .collect()
}

fn in_background(input: &Value) -> bool {
    input.get("run_in_background").and_then(Value::as_bool) == Some(true)
}

/// A launch whose result names the agent it started: Claude Code runs some agents in the background without
/// `run_in_background` in the call, and only this "Async agent launched … agentId: …" result tells.
fn launched_async(result: Option<&crate::view::ToolResult>) -> bool {
    result.is_some_and(|r| crate::view::named_agent(&r.content).is_some())
}

/// When top-level tool call `id` was made.
fn started_at(items: &[Item], id: &str) -> Option<i64> {
    items.iter().find_map(|i| match i {
        Item::Tool { id: tid, at, .. } if tid == id => *at,
        _ => None,
    })
}

/// The tab: Running and Finished, each folding.
pub(crate) fn tasks_tab(pane: Pane) -> Element {
    // Unix seconds, renewed every second while a task runs: the running cards' durations read it.
    let now = Signal::new(now_unix());
    gui::Effect::new(move || {
        let _ = now.get();
        if pane
            .transcript
            .with(|t| !t.header().running_tasks.is_empty())
        {
            gui::clock::after(Duration::from_secs(1), move || now.set(now_unix()));
        }
    });
    let running_open = Signal::new(true);
    let finished_open = Signal::new(true);
    column(8.0)
        .named("tasks-tab")
        .child(dynamic_view(
            move || {
                pane.transcript.with(|t| {
                    let running = &t.header().running_tasks;
                    (
                        running_cards(t.items(), running),
                        finished_cards(t.items(), running),
                    )
                })
            },
            move |(running, finished): &(Vec<Card>, Vec<Card>)| {
                if running.is_empty() && finished.is_empty() {
                    return text("No background tasks in the loaded history.")
                        .text_size(12.0)
                        .text_color(theme().muted_foreground)
                        .into_element();
                }
                let mut c = column(8.0);
                if !running.is_empty() {
                    c = c.child(group("Running", running, running_open, pane, Some(now)));
                }
                if !finished.is_empty() {
                    c = c
                        .when(!running.is_empty(), |c| c.child(gui::div().height(8.0)))
                        .child(group("Finished", finished, finished_open, pane, None));
                }
                c.into_element()
            },
        ))
        .into_element()
}

/// A group's title with its count, which folds it, and its cards while open. `now`: for running cards.
fn group(
    title: &'static str,
    cards: &[Card],
    open: Signal<bool>,
    pane: Pane,
    now: Option<Signal<i64>>,
) -> Element {
    let t = theme();
    let cards = cards.to_vec();
    let n = cards.len();
    column(8.0)
        .child(
            row(4.0)
                .named("tasks-group")
                .cursor(Cursor::Pointer)
                .on_click(move |_| open.update(|o| *o = !*o))
                .child(
                    text(format!("{title} {n}"))
                        .text_size(12.0)
                        .font_weight(500)
                        .text_color(t.muted_foreground),
                )
                .child(dynamic_view(
                    move || open.get(),
                    move |o: &bool| {
                        icon(if *o {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        })
                        .size(12.0)
                        .text_color(theme().muted_foreground)
                        .into_element()
                    },
                )),
        )
        .child(dynamic_view(
            move || open.get(),
            move |o: &bool| {
                if !*o {
                    return Element::Empty;
                }
                column(8.0)
                    .children(cards.iter().map(|c| card(c, pane, now)))
                    .into_element()
            },
        ))
        .into_element()
}

/// One task: a blue dot while it runs, Bot or Terminal, what it does, → for an agent's tab, and how long it
/// has run.
fn card(c: &Card, pane: Pane, now: Option<Signal<i64>>) -> Element {
    let t = theme();
    let started = c.started;
    let elapsed = now.and_then(|now| {
        let started = started?;
        Some(gui::text_bound(move || {
            present::duration(u64::try_from(now.get().saturating_sub(started)).unwrap_or(0))
        }))
    });
    row(8.0)
        .named("task-card")
        .padding_x(12.0)
        .height(40.0)
        .radius(10.0)
        .background(t.muted)
        .when(now.is_some(), |r| r.child(dot(Color::hex(BLUE), 6.0)))
        .child(
            icon(if c.agent.is_some() {
                Icon::Bot
            } else {
                Icon::Terminal
            })
            .size(14.0)
            .text_color(t.muted_foreground),
        )
        .child(
            text(c.description.clone())
                .text_size(12.0)
                .truncate(true)
                .min_width(0.0)
                .flex_grow(1.0),
        )
        .when_some(c.agent.clone(), |r, id| {
            r.cursor(Cursor::Pointer)
                .on_click(move |_| open_agent(pane, id.clone()))
                .child(
                    icon(Icon::ArrowRight)
                        .size(12.0)
                        .text_color(t.muted_foreground),
                )
        })
        .when_some(elapsed, |r, e| {
            r.child(
                e.text_size(12.0)
                    .text_color(t.muted_foreground)
                    .nowrap(true),
            )
        })
        .into_element()
}
