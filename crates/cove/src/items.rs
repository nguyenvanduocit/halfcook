//! The transcript's items: messages, thinking, tool calls with their diffs, and the cards that wait for the
//! user (permission, question, plan, MCP request).

use cove_proto::{ElicitationAction, ImageId, PermissionDecision, Request, RequestId, SessionId};
use std::rc::Rc;

use gui::component::{dynamic_view, show};
use gui::prelude::*;
use gui::{
    Color, Computed, Div, Element, Icon, ImageSource, Signal, div, icon, image, text, text_bound,
};
use serde_json::Value;
use shadcn::{
    BadgeVariant, BubbleAlign, BubbleProps, BubbleVariant, ButtonSize, ButtonVariant,
    CodeBlockContentProps, CodeBlockProps, MessageProps, Shimmer, ShimmerExt, badge, bubble,
    button, code_block, input, message, native_select, native_select_option, tabs, theme, tooltip,
};

use crate::app::{
    AMBER, App, BLUE, GREEN, Pane, RED, Shot, State, VIOLET, column, mono, open_url, row, send,
    send_open,
};
use crate::diff::{FileDiff, Line, ToolBody};
use crate::net::Cmd;
use crate::present::{self, Picked};
use crate::view::{Item, PendingCard, ToolResult};

/// Longest text shown in a tool body or result before it is cut.
const MAX_TOOL_TEXT: usize = 6000;
/// Most diff or listing lines shown per tool call.
const MAX_LINES: usize = 400;

/// What an item's view needs: the app, the pane it shows in (its session, and which folds are open), and whether
/// its answer is still being written (a call with no result then runs, else it was cancelled).
#[derive(Clone)]
pub(crate) struct Cx {
    pub(crate) app: App,
    pub(crate) pane: Pane,
    pub(crate) live: bool,
}

/// `img` `height` pixels high, keeping its aspect; narrower and shorter when that is wider than its parent.
pub(crate) fn picture(img: &ImageSource, height: f32) -> Div {
    let (w, h) = img.size();
    let ratio = if h == 0 {
        1.0
    } else {
        f32::from(u16::try_from(w).unwrap_or(u16::MAX))
            / f32::from(u16::try_from(h).unwrap_or(u16::MAX))
    };
    div()
        .width(height * ratio)
        .max_width(pct(100.0))
        .aspect_ratio(ratio)
        .radius(8.0)
        .overflow(Overflow::Hidden)
        .child(image(img.clone()).width(pct(100.0)).height(pct(100.0)))
}

/// The icon beside a tool call's name.
pub(crate) fn tool_icon(name: &str) -> Icon {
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
    // Tool calls and thinking are step rows with their own spacing; everything else gets room.
    let space = if matches!(item, Item::Tool { .. } | Item::Thinking { .. }) {
        0.0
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
        Item::User {
            text: body,
            images,
            files,
            ..
        } => {
            let end = BubbleProps::default()
                .variant(BubbleVariant::Secondary)
                .align(BubbleAlign::End);
            message(MessageProps::default().align(BubbleAlign::End), |root| {
                root.content(|c| {
                    let c = if body.is_empty() {
                        c
                    } else {
                        c.child(bubble(end, text(body.clone()).line_height(21.0)))
                    };
                    let c = if images.is_empty() {
                        c
                    } else {
                        c.child(sent_images(cx.app.s, images))
                    };
                    if files.is_empty() {
                        c
                    } else {
                        c.child(sent_files(cx, files))
                    }
                })
            })
            .into_element()
        }
        Item::Assistant { markdown: md } => div()
            .child(crate::chat_text::reply(md, &|src, alt| {
                reply_picture(cx, src, alt)
            }))
            .into_element(),
        Item::Thinking { text: body } => thought(cx, &format!("thinking/{key}"), body, false),
        Item::Tool {
            id,
            name,
            input,
            body,
            result,
            children,
            ..
        } if crate::view::is_agent(name) => agent_rows(cx, id, input, result.as_ref(), children),
        Item::Tool { name, input, .. } if name == "SendMessage" => sent_row(cx, input),
        // Shown once the call has a result; until then the question card below it is where it is answered.
        Item::Tool { name, body, .. } if name == "AskUserQuestion" => match body {
            ToolBody::Asked(asked) => asked_list(asked).into_element(),
            _ => Element::Empty,
        },
        Item::Tool {
            id,
            name,
            input,
            body,
            result,
            children,
            ..
        } => tool_card(cx, id, name, input, body, result.as_ref(), children),
        Item::Pending { request_id, card } => pending_card(cx, request_id, card),
        Item::Done { usd: None, .. } => Element::Empty,
        Item::Done { usd: Some(usd), .. } => row(0.0)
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

/// A thought as a step row that opens to its words. The one Claude is writing shimmers and stands open.
pub(crate) fn thought(cx: &Cx, key: &str, words: &str, writing: bool) -> Element {
    let words = words.trim().to_owned();
    let s = Step {
        glyph: Icon::Brain,
        label: "Thinking".to_owned(),
        detail: String::new(),
        loading: writing,
        failed: false,
        open_by_default: writing,
    };
    let body: Option<Rc<dyn Fn() -> Element>> = (!words.is_empty()).then(|| {
        Rc::new(move || {
            section(
                crate::chat_text::plain(&words)
                    .text_size(13.0)
                    .line_height(20.0)
                    .italic(true)
                    .text_color(theme().muted_foreground),
            )
            .into_element()
        }) as Rc<dyn Fn() -> Element>
    });
    step(cx, key, s, Opens::Card, None, body)
}

/// A sent message's images, each shown once loaded.
fn sent_images(s: State, ids: &[ImageId]) -> Div {
    // As wide as the message, so a picture wider than that shrinks instead of spilling out of the pane.
    let mut r = row(6.0)
        .flex_wrap(true)
        .width(pct(100.0))
        .justify_content(Justify::End);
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

/// The files a sent prompt carried, as chips; clicking one asks where to save it on this Mac.
fn sent_files(cx: &Cx, files: &[cove_proto::FileRef]) -> Div {
    let mut r = row(6.0)
        .flex_wrap(true)
        .width(pct(100.0))
        .justify_content(Justify::End);
    for f in files {
        let (app, f) = (cx.app.clone(), f.clone());
        let chip = crate::attach_files::chip(&f.name, f.size, Element::Empty);
        r = r.child(
            div()
                .aria_label(format!("Save {}", f.name))
                .cursor(Cursor::Pointer)
                .child(chip)
                .on_click(move |_| save_file(&app, &f)),
        );
    }
    r
}

/// Asks where to save `f` (macOS's `choose file name`, off the UI thread), then has the host send it there.
fn save_file(app: &App, f: &cove_proto::FileRef) {
    let Some((host, session)) = app.s.pane.open.get_untracked() else {
        return;
    };
    let (file, name, app) = (f.id.clone(), f.name.clone(), app.clone());
    let chosen = gui::mailbox(move |to: Result<Option<std::path::PathBuf>, String>| match to {
        Ok(Some(to)) => send(
            &app,
            Cmd::SaveFile {
                host: host.clone(),
                session: session.clone(),
                file: file.clone(),
                to,
            },
        ),
        Ok(None) => {}
        Err(e) => crate::app::fail(e),
    });
    let spawned = std::thread::Builder::new()
        .name("file-saver".to_owned())
        .spawn(move || {
            // The window closed: nothing to save for.
            let _ = chosen.send(crate::attach_files::choose_save_path(&name));
        });
    if let Err(e) = spawned {
        crate::app::fail(format!("Could not open the save dialog: {e}"));
    }
}

/// An image a reply names: an http(s) URL this app downloads, or a file on the session's host (absolute,
/// `~/`-relative or relative to its project). Asked for once it shows; other sources show as their alt text.
fn reply_picture(cx: &Cx, src: &str, alt: &str) -> Element {
    let t = theme();
    let label = if alt.is_empty() { src } else { alt }.to_owned();
    let web = src.starts_with("https://") || src.starts_with("http://");
    let on_host = !src.contains("://") || src.starts_with("file://");
    let open = cx.pane.open.get_untracked();
    let Some((host, session)) = open.filter(|_| web || on_host) else {
        return text(format!("[image: {label}]"))
            .text_color(t.muted_foreground)
            .into_element();
    };
    // A URL looks the same from every session; a path means a file on one session's host.
    let key = if web {
        src.to_owned()
    } else {
        format!("{host}\n{}\n{src}", session.0)
    };
    let (app, wanted, source) = (cx.app.clone(), key.clone(), src.to_owned());
    gui::on_mounted(move || {
        let mut missing = false;
        app.s.images.update(|m| {
            if !m.contains_key(&wanted) {
                m.insert(wanted.clone(), Shot::Loading);
                missing = true;
            }
        });
        if missing {
            send(
                &app,
                if web {
                    Cmd::FetchImage {
                        url: source,
                        key: wanted,
                    }
                } else {
                    Cmd::ReadImage {
                        host,
                        session,
                        path: source,
                        key: wanted,
                    }
                },
            );
        }
    });
    shot_view(cx.app.s, key, label)
}

/// The images a tool result carries, decoded once they show; `key` names the tool call.
fn result_pictures(cx: &Cx, key: &str, images: &[&str]) -> Div {
    let mut col = column(8.0);
    for (i, data) in images.iter().enumerate() {
        let key = format!("{key}/image/{i}");
        let (app, wanted, data) = (cx.app.clone(), key.clone(), (*data).to_owned());
        gui::on_mounted(move || {
            let mut missing = false;
            app.s.images.update(|m| {
                if !m.contains_key(&wanted) {
                    m.insert(wanted.clone(), Shot::Loading);
                    missing = true;
                }
            });
            if missing {
                send(
                    &app,
                    Cmd::DecodeImage {
                        data_base64: data,
                        key: wanted,
                    },
                );
            }
        });
        col = col.child(shot_view(cx.app.s, key, "image".to_owned()));
    }
    col
}

/// The image under `key` in the image cache, at most 320 pixels high; `label` names it when it cannot show.
fn shot_view(s: State, key: String, label: String) -> Element {
    dynamic_view(
        move || s.images.with(|m| m.get(&key).cloned()),
        move |shot: &Option<Shot>| {
            let t = theme();
            match shot {
                Some(Shot::Ready(img)) => picture(img, 320.0).into_element(),
                Some(Shot::Failed(e)) => text(format!("{label}: image unavailable ({e})"))
                    .text_size(13.0)
                    .text_color(t.muted_foreground)
                    .into_element(),
                Some(Shot::Loading) | None => text("loading image…")
                    .text_size(13.0)
                    .text_color(t.muted_foreground)
                    .into_element(),
            }
        },
    )
    .into_element()
}

/// What a step row says: a muted icon and label, and a detail after the label.
pub(crate) struct Step {
    pub glyph: Icon,
    pub label: String,
    pub detail: String,
    /// Still working: the label shimmers.
    pub loading: bool,
    /// Failed: a red warning stands for the icon.
    pub failed: bool,
    /// Open until the user closes it.
    pub open_by_default: bool,
}

/// How an open step shows what it holds.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Opens {
    /// One call's details in a card hanging from the row.
    Card,
    /// Rows of their own under the row, behind a vertical line; at most `max_height` tall, then scrolled.
    Rows { max_height: Option<f32> },
}

/// Where the rows a step opens start, from the column's edge: the row's label sits there too.
const RAIL_OFFSET: f32 = 21.0;

/// One step of a turn as a row: its icon, its label, its detail. Hovering or opening it brightens it and shows a
/// chevron where the icon was; clicking it opens `body`, built only while open. The open state is kept by `key`
/// across re-renders: the key is in the pane's set while the step differs from `open_by_default`.
pub(crate) fn step(
    cx: &Cx,
    key: &str,
    s: Step,
    opens: Opens,
    trail: Option<Element>,
    body: Option<Rc<dyn Fn() -> Element>>,
) -> Element {
    let t = theme();
    let expanded = cx.pane.expanded;
    let (k1, k2) = (key.to_owned(), key.to_owned());
    let default = s.open_by_default;
    let open = Computed::new(move || expanded.with(|o| o.contains(&k1)) != default);
    let hovered = Signal::new(false);
    let can_open = body.is_some();
    let active = move || hovered.get() || open.get();
    let (glyph, failed) = (s.glyph, s.failed);
    let slot = div()
        .width(22.0)
        .height(22.0)
        .margin_right(4.0)
        .display(Display::Flex)
        .align_items(Align::Center)
        .justify_content(Justify::Center)
        .flex_shrink(0.0)
        .child(dynamic_view(
            move || (can_open && active(), open.get(), active()),
            move |&(chevron, is_open, lit): &(bool, bool, bool)| {
                let (glyph, color) = if chevron {
                    let g = if is_open {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    };
                    (g, t.foreground)
                } else if failed {
                    (Icon::TriangleAlert, t.destructive.opacity(0.8))
                } else {
                    (
                        glyph,
                        if lit {
                            t.foreground
                        } else {
                            t.muted_foreground
                        },
                    )
                };
                icon(glyph).size(12.0).text_color(color).into_element()
            },
        ));
    // Read once here: a style closure runs where the node resolves, outside the theme's scope.
    let (fg, muted_fg) = (t.foreground, t.muted_foreground);
    let label_color = move || if active() { fg } else { muted_fg };
    let label = text(s.label)
        .text_size(14.0)
        .nowrap(true)
        .flex_shrink(0.0)
        .text_color(label_color);
    let label = if s.loading {
        label
            .text_color(t.foreground.opacity(0.72))
            .shimmer(Shimmer::default())
            .into_element()
    } else {
        label.into_element()
    };
    let card = opens == Opens::Card;
    let header = row(0.0)
        .named("step")
        .padding_x(8.0)
        .padding_y(4.0)
        .border(1.0)
        .border_color(move || {
            if card && open.get() {
                t.border
            } else {
                Color::TRANSPARENT
            }
        })
        .radius_top(move || if !card && open.get() { 999.0 } else { 10.0 })
        .radius_bottom(move || match (card, open.get()) {
            (true, true) => 0.0,
            (false, true) => 999.0,
            _ => 10.0,
        })
        .background(move || open.get().then_some(t.muted))
        .on_hover(move |on| hovered.set(on))
        .when(can_open, |r| {
            r.cursor(Cursor::Pointer).on_click(move |_| {
                expanded.update(|o| {
                    if !o.remove(&k2) {
                        o.insert(k2.clone());
                    }
                });
            })
        })
        .child(slot)
        .child(
            row(8.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .overflow(Overflow::Hidden)
                .child(label)
                .when(!s.detail.is_empty(), |r| {
                    r.child(
                        text(s.detail)
                            .text_size(14.0)
                            .truncate(true)
                            .flex_shrink(1.0)
                            .min_width(0.0)
                            .text_color(label_color),
                    )
                }),
        )
        .when_some(trail, Div::child);
    let opened = body.map(|body| {
        show(
            move || open.get(),
            move || match opens {
                Opens::Card => div()
                    .border(1.0)
                    .border_top(0.0)
                    .border_color(theme().border)
                    .radius_bottom(10.0)
                    .max_height(400.0)
                    .overflow(Overflow::Scroll)
                    .child(body()),
                Opens::Rows { max_height } => div()
                    .padding_x(13.0)
                    .padding_top(4.0)
                    .when_some(max_height, |d, h| {
                        d.max_height(h).overflow(Overflow::Scroll)
                    })
                    .child(rail(body())),
            },
        )
    });
    column(0.0)
        .margin_x(-13.0)
        .margin_bottom(4.0)
        .child(header)
        .when_some(opened, Div::child)
        .into_element()
}

/// `rows` indented behind a thin vertical line, as an open step's rows.
pub(crate) fn rail(rows: impl IntoElement) -> Div {
    div()
        .margin_left(1.0)
        .padding_left(RAIL_OFFSET - 2.0)
        .border_left(1.0)
        .border_color(theme().border)
        .child(rows)
}

/// What a tool call is called on its row: the kind of work, its detail beside it.
fn tool_label(name: &str) -> &str {
    match name {
        "Bash" | "BashOutput" | "KillShell" => "Shell",
        "Edit" | "MultiEdit" | "NotebookEdit" => "Edit",
        "Grep" | "Glob" | "WebSearch" => "Search",
        "WebFetch" => "Fetch",
        "Task" | "Agent" => "Agent",
        "TodoWrite" => "Todos",
        other => other,
    }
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
    let s = Step {
        glyph: tool_icon(name),
        label: tool_label(name).to_owned(),
        detail: present::tool_summary(name, input),
        loading: result.is_none() && cx.live,
        failed: result.is_some_and(|r| r.is_error),
        open_by_default: false,
    };
    let trail = matches!(name, "Task" | "Agent").then(|| open_agent(cx.pane, id));
    let (inner, name, body, result, children) = (
        cx.clone(),
        name.to_owned(),
        body.clone(),
        result.cloned(),
        children.to_vec(),
    );
    let key = format!("tool/{id}");
    let step_key = key.clone();
    step(
        cx,
        &step_key,
        s,
        Opens::Card,
        trail,
        Some(Rc::new(move || {
            tool_body(&inner, &key, &name, &body, result.as_ref(), &children).into_element()
        })),
    )
}

/// An agent the main session launched, as content: "Ran subagent" with what it does and its model, then, once
/// it answered, "Report from subagent". Either opens the agent in the right pane.
fn agent_rows(cx: &Cx, id: &str, input: &Value, result: Option<&ToolResult>, children: &[Item]) -> Element {
    let what = present::tool_summary("Agent", input);
    let model = input.get("model").and_then(Value::as_str).map(present::model_name);
    let reported = has_report(result, children);
    let (pane, tool) = (cx.pane, id.to_owned());
    let running = move || {
        pane.transcript.with(|t| {
            t.header()
                .running_tasks
                .iter()
                .any(|x| x.tool_use_id.as_deref() == Some(tool.as_str()))
        })
    };
    let launched = agent_row("agent-launched", id, cx.pane, "Ran subagent", &what, model, false);
    let (pane, tool, what) = (cx.pane, id.to_owned(), what.clone());
    column(10.0)
        .child(launched)
        .child(dynamic_view(
            move || reported && !running(),
            move |done: &bool| {
                if *done {
                    agent_row("agent-report", &tool, pane, "Report from subagent", &what, None, true)
                } else {
                    Element::Empty
                }
            },
        ))
        .into_element()
}

/// Words the main session sent: to one of its agents, "Sent to subagent" with what it does, opening it; to anyone
/// else, "Sent to" with the recipient.
fn sent_row(cx: &Cx, input: &Value) -> Element {
    let to = input.get("to").and_then(Value::as_str).unwrap_or_default();
    let agent = cx.pane.transcript.with_untracked(|t| match t.agent(to) {
        Some(Item::Tool { id, input, .. }) => Some((id.clone(), present::tool_summary("Agent", input))),
        _ => None,
    });
    match agent {
        Some((id, what)) => agent_row("agent-sent", &id, cx.pane, "Sent to subagent", &what, None, true),
        None => {
            let t = theme();
            row(8.0)
                .named("sent-to")
                .child(text("Sent to").text_color(t.muted_foreground).flex_shrink(0.0))
                .child(text(to.to_owned()).truncate(true).min_width(0.0))
                .into_element()
        }
    }
}

/// One clickable agent row: a muted `label`, what the agent does, then its model or a chevron.
fn agent_row(
    name: &'static str,
    id: &str,
    pane: Pane,
    label: &str,
    what: &str,
    model: Option<String>,
    chevron: bool,
) -> Element {
    let t = theme();
    let id = id.to_owned();
    row(8.0)
        .named(name)
        .cursor(Cursor::Pointer)
        .on_click(move |_| crate::side_tabs::open_agent(pane, id.clone()))
        .child(text(label.to_owned()).text_color(t.muted_foreground).flex_shrink(0.0))
        .child(text(what.to_owned()).truncate(true).min_width(0.0))
        .when_some(model, |r, m| r.child(text(m).text_color(t.muted_foreground).flex_shrink(0.0)))
        .when(chevron, |r| {
            r.child(icon(Icon::ChevronRight).size(14.0).text_color(t.muted_foreground))
        })
        .into_element()
}

/// The agent answered: a foreground agent's result is its report; a background one's is its last reply.
fn has_report(result: Option<&ToolResult>, children: &[Item]) -> bool {
    let launched_only = result.is_some_and(|r| {
        r.content
            .to_string()
            .contains("Async agent launched")
    });
    if result.is_some() && !launched_only {
        return true;
    }
    launched_only && matches!(children.last(), Some(Item::Assistant { .. }))
}

/// Opens the agent of tool call `id` in the right pane, where it can be watched beside the conversation.
fn open_agent(s: Pane, id: &str) -> Element {
    let id = id.to_owned();
    tooltip(
        button(ButtonVariant::Ghost, ButtonSize::IconSm)
            .named("open-agent")
            .aria_label("Open agent")
            .child(icon(Icon::ExternalLink).size(12.0))
            .on_click(move |_| crate::side_tabs::open_agent(s, id.clone())),
        text("Open agent"),
    )
    .into_element()
}

fn tool_body(
    cx: &Cx,
    key: &str,
    name: &str,
    body: &ToolBody,
    result: Option<&ToolResult>,
    children: &[Item],
) -> Div {
    let t = theme();
    let input = match body {
        ToolBody::Diff(d) => diff_view(d),
        ToolBody::NewFile {
            path,
            text: content,
        } => column(0.0)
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
        ToolBody::Asked(asked) => asked_list(asked),
        ToolBody::Raw(v) => tool_text(&present::cut(
            &present::tool_input_text(name, v),
            MAX_TOOL_TEXT,
        )),
    };
    let mut col = column(0.0).child(section(input));
    if let Some(r) = result {
        let shown = present::cut(&present::result_text(&r.content), MAX_TOOL_TEXT);
        let images = present::result_images(&r.content);
        let mut out = column(8.0);
        if !shown.trim().is_empty() || images.is_empty() {
            out = out.child(tool_text(&shown).text_color(if r.is_error {
                t.destructive
            } else {
                t.muted_foreground
            }));
        }
        if !images.is_empty() {
            out = out.child(result_pictures(cx, key, &images));
        }
        col = col.child(section(out).border_top(1.0).border_color(t.border));
    }
    if !children.is_empty() {
        let nested = children
            .iter()
            .enumerate()
            .map(|(i, c)| item_view(cx, &format!("{key}/{i}"), c));
        col = col.child(
            section(column(10.0).children(nested))
                .border_top(1.0)
                .border_color(t.border),
        );
    }
    col
}

/// Where a step's label starts inside its row: the row's padding, the icon slot and its gap.
const LABEL_INSET: f32 = 34.0;

/// One part of an open card, starting under the row's label: its input, its output, or the steps it ran.
fn section(content: impl IntoElement) -> Div {
    div()
        .padding_left(LABEL_INSET)
        .padding_right(12.0)
        .padding_y(8.0)
        .child(content)
}

/// Monospaced, wrapped, selectable text inside a tool card.
fn tool_text(s: &str) -> Div {
    div().child(
        crate::chat_text::plain(s)
            .font_family(FontFamily::GEIST_MONO)
            .text_size(12.0)
            .line_height(18.0),
    )
}

/// `source` in a wrapped code block, highlighted as `language` when it is known.
pub(crate) fn code(source: String, language: &str) -> Div {
    code_block(
        CodeBlockProps::default(),
        CodeBlockContentProps::default().wrap(true),
        source,
    )
    .language(language)
    .build()
    .max_height(360.0)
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
    let t = theme();
    column(10.0)
        .padding(12.0)
        .radius(10.0)
        .border(1.0)
        .border_color(t.border)
        .background(t.card)
        .child(
            row(8.0)
                .child(icon(glyph).size(16.0).text_color(accent))
                .child(text(title.into()).font_weight(600)),
        )
}

/// The grammar a tool's input summary reads as.
fn tool_language(name: &str) -> &'static str {
    match name {
        "Bash" | "BashOutput" => "bash",
        _ => "",
    }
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
            .child(code(
                present::tool_summary(tool_name, input),
                tool_language(tool_name),
            ))
            .when_some(decision_reason.clone(), |c, why| {
                c.child(text(why).text_size(13.0).text_color(t.muted_foreground))
            })
            .child(
                row(8.0)
                    .child(decide(
                        "Allow once",
                        ButtonVariant::Default,
                        PermissionDecision::Allow,
                    ))
                    .when(*can_always, |r| {
                        r.child(decide(
                            "Always allow",
                            ButtonVariant::Outline,
                            PermissionDecision::AllowAlways,
                        ))
                    })
                    .child(decide(
                        "Deny",
                        ButtonVariant::Ghost,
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
                    .child(crate::chat_text::reply(plan, &|src, alt| {
                        reply_picture(cx, src, alt)
                    })),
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

/// An answered question, as an event in the conversation: a "Claude asked" card holding the question and the
/// user's answer; several questions as tabs titled by their headers.
fn asked_list(asked: &[present::Asked]) -> Div {
    let card = card_box(theme().muted_foreground, Icon::CircleHelp, "Claude asked").named("asked");
    let [one] = asked else {
        let asked = asked.to_vec();
        return card.child(tabs(gui::Bind::default_value("0".to_owned()), move |cx| {
            let mut parts = vec![cx.list(|l| {
                asked
                    .iter()
                    .enumerate()
                    .map(|(i, a)| {
                        let title = if a.header.is_empty() {
                            format!("Question {}", i.saturating_add(1))
                        } else {
                            a.header.clone()
                        };
                        l.trigger(i.to_string(), title)
                    })
                    .collect()
            })];
            parts.extend(
                asked
                    .iter()
                    .enumerate()
                    .map(|(i, a)| cx.content(i.to_string()).child(asked_answer(a)).finish()),
            );
            parts
        }));
    };
    card.child(
        column(6.0)
            .when(!one.header.is_empty(), |c| {
                c.child(row(0.0).child(badge(BadgeVariant::Secondary).child(one.header.clone())))
            })
            .child(asked_answer(one)),
    )
}

/// The question in muted words, then the answer with a check, or "Not answered".
fn asked_answer(a: &present::Asked) -> Div {
    let t = theme();
    let answer = match &a.answer {
        Some(answer) => row(6.0)
            .align_items(Align::Start)
            .child(icon(Icon::Check).size(14.0).text_color(Color::hex(GREEN)).margin_top(3.0))
            .child(text(answer.clone()).font_weight(500).min_width(0.0)),
        None => row(0.0).child(text("Not answered").italic(true).text_color(t.muted_foreground)),
    };
    column(6.0)
        .child(
            text(a.question.clone())
                .text_size(13.0)
                .line_height(20.0)
                .text_color(t.muted_foreground),
        )
        .child(answer)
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
