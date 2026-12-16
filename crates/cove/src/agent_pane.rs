//! A background agent in the right pane: what it was asked, whether it still runs, its live transcript, and Stop.
//! The transcript is the steps nested under the `Agent`/`Task` tool call that launched it.
use cove_proto::{Request, TaskInfo};
use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Color, Element, Icon, icon, text, text_bound};
use shadcn::{ButtonSize, ButtonVariant, button, theme, tooltip};

use crate::app::{App, BLUE, Pane, column, dot, row, send_open};
use crate::items::{Cx, item_view};
use crate::present;
use crate::view::Item;

/// The launching tool call, compared whole to skip a redraw. Its only floats are costs, never NaN, so equality is total.
#[derive(Debug, Clone, PartialEq)]
struct Tool(Item);

impl Eq for Tool {}

/// The pane for the agent launched by tool call `tool_id`.
pub(crate) fn agent_pane(app: App, pane: Pane, tool_id: String) -> Element {
    let s = pane;
    let t = theme();
    // Its calls with no result show as running: the pane shows the agent while it may still work.
    let cx = Cx {
        app: app.clone(),
        pane,
        live: true,
    };
    let stop_app = app.clone();
    let (id_task, id_title, id_steps) = (tool_id.clone(), tool_id.clone(), tool_id);
    let back = tooltip(
        button(ButtonVariant::Ghost, ButtonSize::IconSm)
            .named("agent-back")
            .aria_label("Back to details")
            .child(icon(Icon::ArrowLeft).size(14.0))
            .on_click(move |_| s.agent_open.set(None)),
        text("Back to details"),
    );
    let header = row(8.0)
        .min_height(36.0)
        .padding_x(12.0)
        .child(back)
        .child(icon(Icon::Bot).size(14.0).text_color(t.muted_foreground))
        .child(
            text_bound(move || title(s, &id_title))
                .font_weight(600)
                .text_size(13.0)
                .truncate(true)
                .flex_grow(1.0)
                .min_width(0.0),
        )
        .child(dynamic_view(
            move || running_task(s, &id_task),
            move |task: &Option<TaskInfo>| state_and_stop(stop_app.clone(), pane, task.clone()),
        ));
    let steps = dynamic_view(
        move || s.transcript.with(|t| t.tool(&id_steps).cloned().map(Tool)),
        move |tool: &Option<Tool>| match tool {
            Some(Tool(Item::Tool { id, children, .. })) if !children.is_empty() => column(10.0)
                .children(
                    children
                        .iter()
                        .enumerate()
                        .map(|(i, c)| item_view(&cx, &format!("agent/{id}/{i}"), c)),
                )
                .into_element(),
            Some(_) => text("No steps yet.")
                .text_size(12.0)
                .text_color(theme().muted_foreground)
                .into_element(),
            None => text("This agent is not in the loaded history.")
                .text_size(12.0)
                .text_color(theme().muted_foreground)
                .into_element(),
        },
    );
    column(0.0)
        .named("agent-pane")
        .width(pct(100.0))
        .height(pct(100.0))
        .background(t.background)
        .border_left(1.0)
        .border_color(t.sidebar_border)
        .child(header)
        .child(
            column(0.0)
                .flex_grow(1.0)
                .min_height(0.0)
                .overflow_y(Overflow::Scroll)
                .padding_x(12.0)
                .padding_bottom(16.0)
                .child(steps),
        )
        .into_element()
}

/// The running task launched by tool call `tool_id`, if it still runs.
fn running_task(s: Pane, tool_id: &str) -> Option<TaskInfo> {
    s.transcript.with(|t| {
        t.header()
            .running_tasks
            .iter()
            .find(|x| x.tool_use_id.as_deref() == Some(tool_id))
            .cloned()
    })
}

/// The task's description while it runs, else the tool call's own summary.
fn title(s: Pane, tool_id: &str) -> String {
    if let Some(task) = running_task(s, tool_id) {
        return task.description;
    }
    s.transcript.with(|t| match t.tool(tool_id) {
        Some(Item::Tool { name, input, .. }) => present::tool_summary(name, input),
        _ => "Agent".to_owned(),
    })
}

/// "Running" with Stop while the task runs, "Finished" once it ended.
fn state_and_stop(app: App, pane: Pane, task: Option<TaskInfo>) -> Element {
    let Some(task) = task else {
        return text("Finished")
            .text_size(12.0)
            .text_color(theme().muted_foreground)
            .into_element();
    };
    let stop = tooltip(
        button(ButtonVariant::Outline, ButtonSize::IconSm)
            .named("agent-stop")
            .aria_label("Stop this agent")
            .child(icon(Icon::Square).size(12.0))
            .on_click(move |_| {
                let task_id = task.id.clone();
                send_open(&app, pane, |session| Request::StopTask { session, task_id });
            }),
        text("Stop this agent"),
    );
    row(8.0)
        .child(dot(Color::hex(BLUE), 6.0))
        .child(text("Running").text_size(12.0).text_color(Color::hex(BLUE)))
        .child(stop)
        .into_element()
}
