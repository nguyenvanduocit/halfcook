//! How the coding-agent block draws what only cove has: Claude's questions, plans and MCP requests waiting for an
//! answer, background agents, and the cost, error and cut-off notes of a turn.
use chatcn::agents::{ToolCallProps, ToolRenderers, ToolSource};
use chatcn::conversation::MessagePartsProps;
use chatcn::planning::{SubagentProps, SubagentStatus, subagent};
use chatcn::{ChatcnMessage, Json};
use cove_proto::{ElicitationAction, ErrorKind, Request, RequestId};
use gui::prelude::*;
use gui::{Color, Computed, Div, Element, Icon, Signal, div, icon, text, text_bound};
use serde_json::Value;
use shadcn::{
    BadgeVariant, ButtonSize, ButtonVariant, badge, button, input, native_select,
    native_select_option, theme,
};

use crate::app::{AMBER, App, BLUE, Pane, VIOLET, column, open_url, row, send_open};
use crate::chat_parts::{
    COST_PART, ELICITATION_TOOL, ERROR_PART, PLAN_TOOL, QUESTION_TOOL, TRUNCATED_PART,
};
use crate::present::{self, Picked};

/// Every chatcn renderer, plus cove's for questions, plans, MCP requests and background agents.
pub(crate) fn renderers(app: &App, pane: Pane) -> ToolRenderers {
    let (q, p, e) = (app.clone(), app.clone(), app.clone());
    ToolRenderers::all()
        .with(QUESTION_TOOL, move |src: ToolSource| {
            asked(src, |id, input| question_card(&q, pane, id, input))
        })
        .with(PLAN_TOOL, move |src: ToolSource| {
            asked(src, |id, input| plan_card(&p, pane, id, input))
        })
        .with(ELICITATION_TOOL, move |src: ToolSource| {
            asked(src, |id, input| elicitation_card(&e, pane, id, input))
        })
        .with_names(&["Task", "Agent"], move |src: ToolSource| {
            agent_card(pane, &src.get())
        })
}

/// Draws cove's data parts: a turn's cost, a failure, a cut-off event.
pub(crate) fn data_parts(
    host: impl Fn() -> String + 'static,
    retry: Option<gui::Callback<Option<String>>>,
) -> impl Fn(Computed<ChatcnMessage>, MessagePartsProps) -> MessagePartsProps {
    let host = std::rc::Rc::new(host);
    move |message, props| {
        let host = host.clone();
        let retry = retry.clone();
        props
            .data(crate::chat_parts::TEXT_PART, move |body: Computed<Json>| {
                gui::component::dynamic_view(
                    move || {
                        (
                            message.with(|m| m.role == chatcn::Role::User),
                            body.with(|v| v.as_str().unwrap_or_default().to_owned()),
                        )
                    },
                    |(user, value): &(bool, String)| {
                        if value.is_empty() {
                            Element::Empty
                        } else if *user {
                            crate::chat_text::plain(value)
                                .line_height(21.0)
                                .into_element()
                        } else {
                            crate::chat_text::reply(value)
                        }
                    },
                )
            })
            .data(crate::chat_parts::COPY_PART, move |_| {
                row(0.0).child(chatcn::conversation::message_action_copy(
                    "Copy response",
                    move || message.with(crate::chat_parts::display_text),
                ))
                .when_some(retry.clone(), |bar, retry| {
                    bar.child(chatcn::conversation::message_action("Retry response", Icon::RotateCcw, move || {
                        retry.call(Some(message.with(|m| m.id.clone())));
                    }))
                })
            })
            .data(COST_PART, |d: Computed<Json>| {
                row(0.0).justify_content(Justify::End).child(
                    text_bound(move || {
                        d.with(|d| {
                            format!("${:.4}", d.get("usd").and_then(Json::as_f64).unwrap_or(0.0))
                        })
                    })
                    .text_size(12.0)
                    .text_color(theme().muted_foreground),
                )
            })
            .data(ERROR_PART, move |d: Computed<Json>| {
                let host = host.clone();
                let t = theme();
                let kind = d.with(|d| {
                    d.get("kind")
                        .cloned()
                        .and_then(|k| serde_json::from_value::<ErrorKind>(k).ok())
                });
                let hint = kind.and_then(|k| present::error_action(k, &host()));
                column(4.0)
                    .padding(10.0)
                    .radius(8.0)
                    .border(1.0)
                    .border_color(t.destructive.opacity(0.4))
                    .child(text_bound(move || {
                        d.with(|d| {
                            d.get("message")
                                .and_then(Json::as_str)
                                .unwrap_or_default()
                                .to_owned()
                        })
                    }))
                    .when_some(hint, |c, h| {
                        c.child(text(h).text_size(12.0).text_color(t.muted_foreground))
                    })
            })
            .data(TRUNCATED_PART, |_| {
                text("The event above was cut to fit the size limit.")
                    .text_size(12.0)
                    .italic(true)
                    .text_color(theme().muted_foreground)
            })
    }
}

/// A waiting request's card while it waits; nothing once answered.
fn asked(src: ToolSource, card: impl FnOnce(RequestId, &Value) -> Element) -> Element {
    let props = src.get();
    match props.approval {
        Some(a) => card(RequestId(a.id), &props.input.unwrap_or(Value::Null)),
        None => Element::Empty,
    }
}

fn card_box(accent: Color, glyph: Icon, title: impl Into<String>) -> Div {
    column(12.0)
        .padding(16.0)
        .radius(12.0)
        .border(1.0)
        .border_color(accent.opacity(0.45))
        .background(accent.opacity(0.08))
        .child(
            row(8.0)
                .child(icon(glyph).size(16.0).text_color(accent))
                .child(text(title.into()).font_weight(600)),
        )
}

fn question_card(app: &App, pane: Pane, request_id: RequestId, fields: &Value) -> Element {
    let t = theme();
    let qs = present::questions(fields.get("questions").unwrap_or(&Value::Null));
    let picked: Signal<Vec<Picked>> = Signal::new(vec![Picked::default(); qs.len()]);
    let mut card = card_box(Color::hex(BLUE), Icon::CircleHelp, "Claude has a question");
    for (qi, q) in qs.iter().enumerate() {
        let mut options = column(6.0);
        for o in &q.options {
            let (label, l2, multi) = (o.label.clone(), o.label.clone(), q.multi);
            let chosen = move || picked.with(|p| p.get(qi).is_some_and(|x| x.labels.contains(&l2)));
            let mark_chosen = chosen.clone();
            let shown = o.label.clone();
            options = options.child(
                row(10.0)
                    .child(
                        button(
                            move || {
                                if chosen() {
                                    ButtonVariant::Default
                                } else {
                                    ButtonVariant::Outline
                                }
                            },
                            ButtonSize::Sm,
                        )
                        .child(text_bound(move || {
                            let mark = match (multi, mark_chosen()) {
                                (false, _) => "",
                                (true, true) => "■ ",
                                (true, false) => "□ ",
                            };
                            format!("{mark}{shown}")
                        }))
                        .on_click(move |_| {
                            picked.update(|p| {
                                if let Some(x) = p.get_mut(qi) {
                                    x.toggle(&label, multi);
                                }
                            });
                        }),
                    )
                    .child(
                        text(o.description.clone())
                            .text_size(12.0)
                            .text_color(t.muted_foreground),
                    ),
            );
        }
        card = card.child(
            column(6.0)
                .when(!q.header.is_empty(), |c| {
                    c.child(row(0.0).child(badge(BadgeVariant::Secondary).child(q.header.clone())))
                })
                .child(text(q.question.clone()).font_weight(500))
                .child(
                    text(if q.multi {
                        "Choose any."
                    } else {
                        "Choose one."
                    })
                    .text_size(12.0)
                    .text_color(t.muted_foreground),
                )
                .child(options)
                .child(input().placeholder("Other…").on_change(move |v: String| {
                    picked.update(|p| {
                        if let Some(x) = p.get_mut(qi) {
                            x.other = v;
                        }
                    });
                })),
        );
    }
    let a = app.clone();
    card.child(
        row(0.0).child(
            button(ButtonVariant::Default, ButtonSize::Sm)
                .child("Submit")
                .on_click(move |_| {
                    let answers = present::answers(&qs, &picked.get_untracked());
                    let rid = request_id.clone();
                    send_open(&a, pane, |session| Request::AnswerQuestion {
                        session,
                        request_id: rid,
                        answers,
                    });
                }),
        ),
    )
    .into_element()
}

fn plan_card(app: &App, pane: Pane, request_id: RequestId, input: &Value) -> Element {
    let t = theme();
    let plan = input
        .get("plan")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mode = Signal::new("acceptEdits".to_owned());
    let options: Vec<_> = present::MODES
        .iter()
        .filter(|(m, _, _)| *m != cove_proto::PermissionMode::Plan)
        .map(|(_, v, label)| native_select_option(v, label))
        .collect();
    let (a, b, r1, r2) = (app.clone(), app.clone(), request_id.clone(), request_id);
    card_box(
        Color::hex(VIOLET),
        Icon::ListChecks,
        "Plan ready for review",
    )
    .child(
        div()
            .padding(10.0)
            .radius(6.0)
            .background(t.background)
            .child(chatcn::content::markdown(
                chatcn::content::MarkdownProps::default().text(plan),
            )),
    )
    .child(
        row(8.0)
            .child(text("Then:").text_size(13.0))
            .child(native_select(options).model(mode))
            .child(
                button(ButtonVariant::Default, ButtonSize::Sm)
                    .child("Approve")
                    .on_click(move |_| {
                        let (rid, mode_after) =
                            (r1.clone(), present::mode_of(&mode.get_untracked()));
                        send_open(&a, pane, |session| Request::AnswerPlan {
                            session,
                            request_id: rid,
                            approve: true,
                            mode_after,
                        });
                    }),
            )
            .child(
                button(ButtonVariant::Outline, ButtonSize::Sm)
                    .child("Keep planning")
                    .on_click(move |_| {
                        let rid = r2.clone();
                        send_open(&b, pane, |session| Request::AnswerPlan {
                            session,
                            request_id: rid,
                            approve: false,
                            mode_after: None,
                        });
                    }),
            ),
    )
    .into_element()
}

fn elicitation_card(app: &App, pane: Pane, request_id: RequestId, input: &Value) -> Element {
    let t = theme();
    let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_owned);
    let (server, message, url) = (
        s("server").unwrap_or_default(),
        s("message").unwrap_or_default(),
        s("url"),
    );
    let reply = |label: &'static str, variant: ButtonVariant, action: ElicitationAction| {
        let (a, rid) = (app.clone(), request_id.clone());
        button(variant, ButtonSize::Sm)
            .child(label)
            .on_click(move |_| {
                let (rid, action) = (rid.clone(), action.clone());
                send_open(&a, pane, |session| Request::AnswerElicitation {
                    session,
                    request_id: rid,
                    action,
                });
            })
    };
    let link = url.map(|u| {
        let target = u.clone();
        row(8.0)
            .child(
                button(ButtonVariant::Secondary, ButtonSize::Sm)
                    .child("Open link")
                    .on_click(move |_| open_url(&target)),
            )
            .child(
                text(u)
                    .text_size(12.0)
                    .text_color(t.muted_foreground)
                    .truncate(true),
            )
    });
    card_box(Color::hex(AMBER), Icon::Info, format!("{server} asks"))
        .child(text(message))
        .when_some(link, |c, l| c.child(l))
        .child(
            row(8.0)
                .child(reply(
                    "Accept",
                    ButtonVariant::Default,
                    ElicitationAction::Accept {
                        content: Value::Object(serde_json::Map::new()),
                    },
                ))
                .child(reply(
                    "Decline",
                    ButtonVariant::Outline,
                    ElicitationAction::Decline,
                )),
        )
        .into_element()
}

/// A background agent: what it was asked, how far it got, and Open to watch it in the side panel.
fn agent_card(pane: Pane, call: &ToolCallProps) -> Element {
    let input = call.input.clone().unwrap_or(Value::Null);
    let output = call.output.clone().unwrap_or(Value::Null);
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let name = s(&input, "description")
        .or_else(|| s(&input, "subagent_type"))
        .unwrap_or_else(|| "Agent".to_owned());
    let status = if call.error_text.is_some() {
        SubagentStatus::Failed
    } else if call.state.is_running() {
        SubagentStatus::Running
    } else {
        SubagentStatus::Done
    };
    let calls = output
        .get("children")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let mut props = SubagentProps::new(name, status)
        .task(s(&input, "prompt"))
        .summary(s(&output, "summary"))
        .error(call.error_text.clone())
        .tool_count((calls > 0).then_some(calls));
    if let Some(id) = s(&output, "tool_use_id") {
        props = props.on_open(move |()| pane.agent_open.set(Some(id.clone())));
    }
    subagent(props).into_element()
}
