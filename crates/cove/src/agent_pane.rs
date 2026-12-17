//! A background agent in a tab of the right panel, drawn as a chat of its own: what it was asked, its steps and replies,
//! whether it still runs with Stop, and a composer whose messages the main session forwards to it.
//! Its items are the ones nested under the `Agent`/`Task` tool call that launched it.
use std::rc::Rc;

use cove_proto::{Request, TaskInfo};
use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Callback, Color, Element, Signal, text};
use shadcn::theme;

use crate::app::{App, BLUE, Pane, Undelivered, column, dot, row, send_open};
use crate::chat::{self, ChatActions, ChatProps, Side, Slot};
use crate::chat_parts;
use crate::conversation::send_prompt;
use crate::items::Cx;
use crate::present;
use crate::view::Item;

/// The tab for the agent launched by tool call `tool_id`: whether it still runs, over its chat. The tab names it.
pub(crate) fn agent_pane(app: App, pane: Pane, tool_id: String) -> Element {
    let s = pane;
    let t = theme();
    let id_task = tool_id.clone();
    let header = row(8.0)
        .min_height(32.0)
        .flex_shrink(0.0)
        .padding_x(16.0)
        .child(dynamic_view(
            move || running_task(s, &id_task),
            |task: &Option<TaskInfo>| state(task.is_some()),
        ));
    column(0.0)
        .named("agent-pane")
        .width(pct(100.0))
        .height(pct(100.0))
        .background(t.background)
        .child(header)
        .child(
            column(0.0)
                .flex_grow(1.0)
                .min_height(0.0)
                .child(agent_chat(app, pane, tool_id)),
        )
        .into_element()
}

/// The agent's chat: its prompt as the first message, then its items grouped into an answer as the main chat
/// groups Claude's.
fn agent_chat(app: App, pane: Pane, tool_id: String) -> Element {
    let s = pane;
    let st = app.s;
    let (turns_id, busy_id, todos_id, send_id, stop_id) = (
        tool_id.clone(),
        tool_id.clone(),
        tool_id.clone(),
        tool_id.clone(),
        tool_id.clone(),
    );
    let (sending_id, stopping_id) = (tool_id.clone(), tool_id);
    let turns = move || {
        let running = running_task(s, &turns_id).is_some();
        s.transcript.with(|t| match t.tool(&turns_id) {
            Some(Item::Tool {
                input,
                children,
                at,
                ..
            }) => {
                let asked = Item::User {
                    text: input["prompt"].as_str().unwrap_or_default().to_owned(),
                    images: Vec::new(),
                    files: vec![],
                    at: *at,
                    from: None,
                };
                let items: Vec<Item> = std::iter::once(asked)
                    .chain(children.iter().cloned())
                    .collect();
                chat_parts::turns(&items, running)
            }
            _ => Vec::new(),
        })
    };
    let send_app = app.clone();
    let send = move |words: String| {
        let words = words.trim().to_owned();
        let Some(agent) = agent_id(s, &send_id) else {
            return false;
        };
        let Some((host, session)) = s.open.get_untracked() else {
            return false;
        };
        if words.is_empty() {
            return false;
        }
        send_prompt(
            &send_app,
            Undelivered {
                host,
                session,
                text: forward_prompt(&agent, &words),
                images: Vec::new(),
                files: Vec::new(),
                error: String::new(),
            },
        );
        true
    };
    let stop_app = app.clone();
    let stop = move || {
        if let Some(task) = running_task(s, &stop_id) {
            send_open(&stop_app, s, |session| Request::StopTask {
                session,
                task_id: task.id,
            });
        }
    };
    let none: Slot = Rc::new(|| Element::Empty);
    chat::chat(ChatProps {
        cx: Cx {
            app,
            pane,
            live: true,
        },
        turns: Rc::new(turns),
        busy: Rc::new(move || running_task(s, &busy_id).is_some()),
        sending: Rc::new(move || {
            let Some(agent) = agent_id(s, &sending_id) else {
                return Vec::new();
            };
            let head = forward_prompt(&agent, "");
            crate::conversation::outgoing(st, s, |text| text.strip_prefix(&head).map(str::to_owned))
        }),
        stopping: Rc::new(move || {
            running_task(s, &stopping_id).is_some_and(|task| {
                crate::app::waiting_for(
                    st,
                    |r| matches!(r, Request::StopTask { task_id, .. } if *task_id == task.id),
                )
            })
        }),
        actions: ChatActions {
            send: Rc::new(send),
            stop: Rc::new(stop),
            retry: None,
            fork: None,
        },
        draft: Signal::new(String::new()),
        queue: Rc::new(Vec::new),
        on_queue: Callback::new(|_: Vec<(String, String)>| {}),
        can_steer: Rc::new(|| false),
        on_steer: Callback::new(|_: String| {}),
        todos: Rc::new(move || {
            s.transcript.with(|t| match t.tool(&todos_id) {
                Some(Item::Tool { children, .. }) => chat_parts::latest_todos(children),
                _ => Vec::new(),
            })
        }),
        modes: Vec::new(),
        mode: Rc::new(String::new),
        on_mode: Callback::new(|_: String| {}),
        on_pick_files: None,
        on_paste: Rc::new(|| false),
        header: none.clone(),
        before_thread: none.clone(),
        banner: none.clone(),
        settings: Rc::new(|_| Element::Empty),
        attachments: none.clone(),
        has_attachments: Rc::new(|| false),
        focus_request: Signal::new(false),
        side_panel: none,
        side: Rc::new(|| Side::Closed),
        placeholder: "Message this agent…".to_owned(),
        queue_placeholder: "Message this agent…".to_owned(),
        empty_title: "No steps yet".to_owned(),
        empty_description: "This agent is not in the loaded history.".to_owned(),
    })
}

/// How the main-session prompt that forwards words to an agent begins.
const FORWARD: &str = "Send this message to background agent ";

/// The main-session prompt that hands `words` to background agent `agent` unchanged.
fn forward_prompt(agent: &str, words: &str) -> String {
    format!(
        "{FORWARD}{agent} with the SendMessage tool, word for word, and do nothing else:\n\n{words}"
    )
}

/// A prompt `forward_prompt` wrote: the user's words show in the agent's view, so the main thread hides it.
pub(crate) fn is_forward(prompt: &str) -> bool {
    prompt.starts_with(FORWARD)
}

/// The agent's id for `SendMessage`: its task id while it runs, else the one its launch result names.
fn agent_id(s: Pane, tool_id: &str) -> Option<String> {
    if let Some(task) = running_task(s, tool_id) {
        return Some(task.id);
    }
    s.transcript.with(|t| match t.tool(tool_id) {
        Some(Item::Tool {
            result: Some(r), ..
        }) => crate::view::named_agent(&r.content),
        _ => None,
    })
}

/// The running task launched by tool call `tool_id`, if it still runs.
pub(crate) fn running_task(s: Pane, tool_id: &str) -> Option<TaskInfo> {
    s.transcript.with(|t| {
        t.header()
            .running_tasks
            .iter()
            .find(|x| x.tool_use_id.as_deref() == Some(tool_id))
            .cloned()
    })
}

/// The task's description while it runs, else the tool call's own summary.
pub(crate) fn title(s: Pane, tool_id: &str) -> String {
    if let Some(task) = running_task(s, tool_id) {
        return task.description;
    }
    s.transcript.with(|t| match t.tool(tool_id) {
        Some(Item::Tool { name, input, .. }) => present::tool_summary(name, input),
        _ => "Agent".to_owned(),
    })
}

/// "Running" while the task runs, "Finished" once it ended. Stop is the composer's.
fn state(running: bool) -> Element {
    if !running {
        return text("Finished")
            .text_size(12.0)
            .text_color(theme().muted_foreground)
            .into_element();
    }
    row(8.0)
        .child(dot(Color::hex(BLUE), 6.0))
        .child(text("Running").text_size(12.0).text_color(Color::hex(BLUE)))
        .into_element()
}
