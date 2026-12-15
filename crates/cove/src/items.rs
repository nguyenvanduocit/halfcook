//! The transcript's items: messages, thinking, tool calls with their diffs, and the cards that wait for the
//! user (permission, question, plan, MCP request).

use chatcn::content::{MarkdownProps, markdown};
use cove_proto::{ElicitationAction, ImageId, PermissionDecision, Request, RequestId, SessionId};
use gui::component::{dynamic_view, show};
use gui::prelude::*;
use gui::{Color, Div, Element, Icon, ImageSource, Signal, div, icon, image, text, text_bound};
use serde_json::Value;
use shadcn::{
    BadgeVariant, ButtonSize, ButtonVariant, badge, button, input, native_select,
    native_select_option, theme, tooltip,
};

use crate::app::{
    AMBER, App, BLUE, GREEN, Pane, RED, Shot, State, VIOLET, column, mono, open_url, row, send_open,
};
use crate::diff::{FileDiff, Line, ToolBody};
use crate::present::{self, Picked};
use crate::view::{Item, PendingCard, ToolResult};

/// Longest text shown in a tool body or result before it is cut.
const MAX_TOOL_TEXT: usize = 6000;
/// Most diff or listing lines shown per tool call.
const MAX_LINES: usize = 400;

/// What an item's view needs: the app, and the pane it shows in (its session, and which folds are open).
#[derive(Clone)]
pub(crate) struct Cx {
    pub(crate) app: App,
    pub(crate) pane: Pane,
}

/// `img` in a box `height` pixels high, its width keeping the aspect.
pub(crate) fn picture(img: &ImageSource, height: f32) -> Div {
    let (w, h) = img.size();
    let width = if h == 0 {
        height
    } else {
        height * f32::from(u16::try_from(w).unwrap_or(u16::MAX))
            / f32::from(u16::try_from(h).unwrap_or(u16::MAX))
    };
    div()
        .width(width)
        .height(height)
        .radius(8.0)
        .overflow(Overflow::Hidden)
        .child(image(img.clone()).width(width).height(height))
}

/// The icon beside a tool call's name.
fn tool_icon(name: &str) -> Icon {
    match name {
        "Bash" | "BashOutput" | "KillShell" => Icon::SquareTerminal,
        "Read" => Icon::FileText,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => Icon::FilePen,
        "Grep" | "Glob" => Icon::FileSearch,
        "WebFetch" | "WebSearch" => Icon::Globe,
        "Task" | "Agent" => Icon::Bot,
        "TodoWrite" => Icon::ListTodo,
        _ => Icon::Code2,
    }
}

/// One transcript item; `key` names it among its siblings (for the open/closed state of folds).
pub(crate) fn item_view(cx: &Cx, key: &str, item: &Item) -> Element {
    // Tool calls and thinking are steps of one turn: they sit close together; everything else gets room.
    let space = if matches!(item, Item::Tool { .. } | Item::Thinking { .. }) {
        1.0
    } else {
        10.0
    };
    div()
        .padding_y(space)
        .child(item_body(cx, key, item))
        .into_element()
}

fn item_body(cx: &Cx, key: &str, item: &Item) -> Element {
    let t = theme();
    match item {
        Item::User { text: body, images } => row(0.0)
            .justify_content(Justify::End)
            .child(
                column(8.0)
                    .max_width(pct(80.0))
                    .padding_x(16.0)
                    .padding_y(10.0)
                    .radius(18.0)
                    .background(t.muted)
                    .when(!body.is_empty(), |c| {
                        c.child(text(body.clone()).line_height(21.0))
                    })
                    .when(!images.is_empty(), |c| {
                        c.child(sent_images(cx.app.s, images))
                    }),
            )
            .into_element(),
        Item::Assistant { markdown: md } => div()
            .child(markdown(MarkdownProps::default().text(md.clone())))
            .into_element(),
        Item::Thinking { text: body } => {
            let body = body.trim().to_owned();
            fold(
                cx,
                &format!("thinking/{key}"),
                text("Thinking").italic(true).text_color(t.muted_foreground),
                move || {
                    div().padding_left(28.0).child(
                        text(body.clone())
                            .text_size(13.0)
                            .italic(true)
                            .text_color(theme().muted_foreground),
                    )
                },
            )
        }
        Item::Tool {
            id,
            name,
            input,
            body,
            result,
            children,
        } => tool_card(cx, id, name, input, body, result.as_ref(), children),
        Item::Pending { request_id, card } => pending_card(cx, request_id, card),
        Item::Cost { usd } => row(0.0)
            .justify_content(Justify::End)
            .child(
                text(format!("${usd:.4}"))
                    .text_size(11.0)
                    .text_color(t.muted_foreground),
            )
            .into_element(),
        Item::Error { kind, message } => column(4.0)
            .padding(12.0)
            .radius(8.0)
            .border(1.0)
            .border_color(t.destructive)
            .child(text(message.clone()).text_color(t.destructive))
            .when_some(
                present::error_action(
                    *kind,
                    &cx.pane
                        .open
                        .with_untracked(|o| o.as_ref().map(|(h, _)| h.clone()))
                        .unwrap_or_default(),
                ),
                |c, action| c.child(text(action).font_weight(500)),
            )
            .into_element(),
        Item::Truncated => text("(the event above was cut to fit the size limit)")
            .text_size(12.0)
            .italic(true)
            .text_color(t.muted_foreground)
            .into_element(),
    }
}

/// A sent message's images, each shown once loaded.
fn sent_images(s: State, ids: &[ImageId]) -> Div {
    let mut r = row(6.0).flex_wrap(true);
    for id in ids {
        let key = id.0.clone();
        r = r.child(dynamic_view(
            move || s.images.with(|m| m.get(&key).cloned()),
            |shot: &Option<Shot>| {
                let t = theme();
                match shot {
                    Some(Shot::Ready(img)) => picture(img, 120.0).into_element(),
                    Some(Shot::Failed(e)) => text(format!("image unavailable: {e}"))
                        .text_size(12.0)
                        .text_color(t.destructive)
                        .into_element(),
                    Some(Shot::Loading) | None => text("loading image…")
                        .text_size(12.0)
                        .text_color(t.muted_foreground)
                        .into_element(),
                }
            },
        ));
    }
    r
}

/// A clickable title that shows `body` while open; open state is kept by `key` across re-renders.
fn fold<E: IntoElement>(
    cx: &Cx,
    key: &str,
    title: impl IntoElement,
    body: impl Fn() -> E + 'static,
) -> Element {
    let expanded = cx.pane.expanded;
    let (k1, k2, k3) = (key.to_owned(), key.to_owned(), key.to_owned());
    let i = Interaction::new();
    column(4.0)
        .child(
            row(8.0)
                .interaction(i)
                .padding_x(6.0)
                .padding_y(4.0)
                .radius(6.0)
                .background(i.hover(Color::TRANSPARENT, theme().muted.opacity(0.6)))
                .cursor(Cursor::Pointer)
                .on_click(move |_| {
                    expanded.update(|o| {
                        if !o.remove(&k1) {
                            o.insert(k1.clone());
                        }
                    });
                })
                .child(dynamic_view(
                    move || expanded.with(|o| o.contains(&k2)),
                    |open: &bool| {
                        icon(if *open {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        })
                        .size(14.0)
                        .text_color(theme().muted_foreground)
                        .into_element()
                    },
                ))
                .child(title),
        )
        .child(show(move || expanded.with(|o| o.contains(&k3)), body))
        .into_element()
}

fn tool_card(
    cx: &Cx,
    id: &str,
    name: &str,
    input: &Value,
    body: &ToolBody,
    result: Option<&ToolResult>,
    children: &[Item],
) -> Element {
    let t = theme();
    // Running and failed calls are marked; a finished call needs no mark.
    let mark = match result {
        None => Some(("…", t.muted_foreground)),
        Some(r) if r.is_error => Some(("✗", t.destructive)),
        Some(_) => None,
    };
    let title = row(8.0)
        .flex_grow(1.0)
        .min_width(0.0)
        .child(
            icon(tool_icon(name))
                .size(14.0)
                .text_color(t.muted_foreground),
        )
        .child(text(name.to_owned()).font_weight(500).text_size(13.0))
        .child(
            text(present::tool_summary(name, input))
                .font_family(FontFamily::GEIST_MONO)
                .text_size(12.0)
                .text_color(t.muted_foreground)
                .truncate(true)
                .flex_grow(1.0)
                .min_width(0.0),
        )
        .when(!children.is_empty(), |r| {
            r.child(
                text(format!("{} steps", children.len()))
                    .text_size(11.0)
                    .text_color(t.muted_foreground),
            )
        })
        .when_some(mark, |r, (m, color)| {
            r.child(text(m).text_size(12.0).text_color(color))
        })
        .when(matches!(name, "Task" | "Agent"), |r| {
            r.child(open_agent(cx.pane, id))
        });
    let (inner, body, result, children) =
        (cx.clone(), body.clone(), result.cloned(), children.to_vec());
    let key = format!("tool/{id}");
    let fold_key = key.clone();
    fold(cx, &fold_key, title, move || {
        tool_body(&inner, &key, &body, result.as_ref(), &children)
    })
}

/// Opens the agent of tool call `id` in the right pane, where it can be watched beside the conversation.
fn open_agent(s: Pane, id: &str) -> Element {
    let id = id.to_owned();
    tooltip(
        button(ButtonVariant::Ghost, ButtonSize::IconSm)
            .named("open-agent")
            .child(icon(Icon::ExternalLink).size(12.0))
            .on_click(move |_| s.agent_open.set(Some(id.clone()))),
        text("Open agent"),
    )
    .into_element()
}

fn tool_body(
    cx: &Cx,
    key: &str,
    body: &ToolBody,
    result: Option<&ToolResult>,
    children: &[Item],
) -> Div {
    let t = theme();
    let mut col = column(8.0).padding_left(28.0).padding_bottom(6.0);
    col = match body {
        ToolBody::Diff(d) => col.child(diff_view(d)),
        ToolBody::NewFile {
            path,
            text: content,
        } => col.child(
            column(0.0)
                .child(
                    text(format!("new file {path}"))
                        .font_weight(600)
                        .font_family(FontFamily::GEIST_MONO)
                        .text_size(12.0),
                )
                .children(
                    content
                        .lines()
                        .take(MAX_LINES)
                        .map(|l| line_view('+', l, Some(Color::hex(GREEN).opacity(0.15)))),
                ),
        ),
        ToolBody::Raw(v) => col.child(
            mono(present::cut(
                &serde_json::to_string_pretty(v).unwrap_or_default(),
                MAX_TOOL_TEXT,
            ))
            .padding(8.0)
            .radius(6.0)
            .background(t.muted),
        ),
    };
    if let Some(r) = result {
        let shown = present::cut(&present::result_text(&r.content), MAX_TOOL_TEXT);
        col = col.child(
            column(2.0)
                .child(
                    text(if r.is_error { "Error" } else { "Result" })
                        .text_size(11.0)
                        .text_color(t.muted_foreground),
                )
                .child(mono(shown).text_color(if r.is_error {
                    t.destructive
                } else {
                    t.foreground
                })),
        );
    }
    if !children.is_empty() {
        let nested = children
            .iter()
            .enumerate()
            .map(|(i, c)| item_view(cx, &format!("{key}/{i}"), c));
        col = col.child(
            column(10.0)
                .padding_left(12.0)
                .border_left(2.0)
                .border_color(t.border)
                .children(nested),
        );
    }
    col
}

fn diff_view(d: &FileDiff) -> Div {
    let t = theme();
    let mut col = column(0.0).child(
        text(d.path.clone())
            .font_weight(600)
            .font_family(FontFamily::GEIST_MONO)
            .text_size(12.0),
    );
    let mut budget = MAX_LINES;
    for h in &d.hunks {
        col = col.child(mono(h.header.clone()).text_color(t.muted_foreground));
        for l in h.lines.iter().take(budget) {
            col = col.child(match l {
                Line::Context(s) => line_view(' ', s, None),
                Line::Added(s) => line_view('+', s, Some(Color::hex(GREEN).opacity(0.15))),
                Line::Removed(s) => line_view('-', s, Some(Color::hex(RED).opacity(0.15))),
            });
        }
        budget = budget.saturating_sub(h.lines.len());
    }
    col
}

fn line_view(sign: char, line: &str, bg: Option<Color>) -> Div {
    mono(format!("{sign} {line}")).background(bg).padding_x(6.0)
}

// ── requests waiting for the user ────────────────────────────────────────────

/// A card asking the user something: tinted by `accent`, with `glyph` beside its title.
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

fn answer(cx: &Cx, req: impl FnOnce(SessionId) -> Request) {
    send_open(&cx.app, cx.pane, req);
}

fn pending_card(cx: &Cx, request_id: &RequestId, card: &PendingCard) -> Element {
    let t = theme();
    match card {
        PendingCard::Permission {
            tool_name,
            input,
            decision_reason,
            can_always,
            ..
        } => {
            let decide =
                |label: &'static str, variant: ButtonVariant, decision: PermissionDecision| {
                    let (cx, rid) = (cx.clone(), request_id.clone());
                    button(variant, ButtonSize::Sm)
                        .child(label)
                        .on_click(move |_| {
                            let (rid, decision) = (rid.clone(), decision.clone());
                            answer(&cx, |session| Request::AnswerPermission {
                                session,
                                request_id: rid,
                                decision,
                            });
                        })
                };
            card_box(
                Color::hex(AMBER),
                Icon::ShieldAlert,
                format!("Allow {tool_name}?"),
            )
            .child(mono(present::tool_summary(tool_name, input)).text_color(t.muted_foreground))
            .when_some(decision_reason.clone(), |c, why| {
                c.child(text(why).text_size(13.0).text_color(t.muted_foreground))
            })
            .child(
                row(8.0)
                    .child(decide(
                        "Allow",
                        ButtonVariant::Default,
                        PermissionDecision::Allow,
                    ))
                    .when(*can_always, |r| {
                        r.child(decide(
                            "Always",
                            ButtonVariant::Secondary,
                            PermissionDecision::AllowAlways,
                        ))
                    })
                    .child(decide(
                        "Deny",
                        ButtonVariant::Outline,
                        PermissionDecision::Deny {
                            message: "The user denied this in cove.".to_owned(),
                        },
                    )),
            )
            .into_element()
        }
        PendingCard::Question { questions } => question_card(cx, request_id, questions),
        PendingCard::Plan { plan } => {
            let mode = Signal::new("acceptEdits".to_owned());
            let options: Vec<_> = present::MODES
                .iter()
                .filter(|(m, _, _)| *m != cove_proto::PermissionMode::Plan)
                .map(|(_, v, label)| native_select_option(v, label))
                .collect();
            let (a, b, r1, r2) = (
                cx.clone(),
                cx.clone(),
                request_id.clone(),
                request_id.clone(),
            );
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
                    .child(markdown(MarkdownProps::default().text(plan.clone()))),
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
                                answer(&a, |session| Request::AnswerPlan {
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
                                answer(&b, |session| Request::AnswerPlan {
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
        PendingCard::Elicitation {
            server,
            message,
            url,
        } => {
            let reply = |label: &'static str, variant: ButtonVariant, action: ElicitationAction| {
                let (cx, rid) = (cx.clone(), request_id.clone());
                button(variant, ButtonSize::Sm)
                    .child(label)
                    .on_click(move |_| {
                        let (rid, action) = (rid.clone(), action.clone());
                        answer(&cx, |session| Request::AnswerElicitation {
                            session,
                            request_id: rid,
                            action,
                        });
                    })
            };
            let link = url.clone().map(|u| {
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
                .child(text(message.clone()))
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
    }
}

fn question_card(cx: &Cx, request_id: &RequestId, questions: &Value) -> Element {
    let t = theme();
    let qs = present::questions(questions);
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
    let (a, rid) = (cx.clone(), request_id.clone());
    card.child(
        row(0.0).child(
            button(ButtonVariant::Default, ButtonSize::Sm)
                .child("Submit")
                .on_click(move |_| {
                    let answers = present::answers(&qs, &picked.get_untracked());
                    let rid = rid.clone();
                    answer(&a, |session| Request::AnswerQuestion {
                        session,
                        request_id: rid,
                        answers,
                    });
                }),
        ),
    )
    .into_element()
}
