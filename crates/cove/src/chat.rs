//! A session's chat: the thread of turns, the dock above the composer (cove's banner, Claude's todos, the queue),
//! the composer, and the side panel beside them. Built from shadcn parts and cove's item views.
use std::rc::Rc;

use gui::component::{dynamic_view, each, show};
use gui::prelude::*;
use gui::{
    Callback, Computed, Element, Icon, Key, KeyEvent, NamedKey, Signal, TextField, div, icon, text,
    text_bound,
};
use shadcn::{
    BadgeVariant, Button, ButtonSize, ButtonVariant, MessageScrollerDirection,
    MessageScrollerProps, PanelConstraints, ResizableOptions, TraceStatus, badge, button,
    message_scroller, message_scroller_provider, resizable_panel_group, spinner, theme, tooltip,
    trace, trace_icon, trace_line, trace_title,
};

use crate::app::{column, row};
use crate::chat_parts::{
    Outgoing, Part, Role, RunState, Stand, Todo, TodoState, Turn, duration, run_state, run_title,
    sending_turn, turn_text,
};
use crate::items::{Cx, Step, item_view, step, thought};
use crate::model_settings::quiet_select;
use crate::view::Item;

/// Where the thread and the composer sit: one centred column.
const COLUMN: f32 = 760.0;
/// Narrower than this, the composer's pickers show only their glyphs, so its toolbar stays on one line.
const COMPOSER_COMPACT: f32 = 560.0;
/// The tallest an open run of steps grows before it scrolls.
const RUN_MAX_HEIGHT: f32 = 460.0;

/// A piece of the chat its owner draws.
pub(crate) type Slot = Rc<dyn Fn() -> Element>;

/// What the chat's buttons and keys do.
#[derive(Clone)]
pub(crate) struct ChatActions {
    /// Sends a prompt in any status (the host queues one sent during a turn); `true` when it went.
    pub send: Rc<dyn Fn(String) -> bool>,
    pub stop: Rc<dyn Fn()>,
    /// Sends again the prompt of the answer with this turn key; `None`: answers have no Retry.
    pub retry: Option<Rc<dyn Fn(String)>>,
    /// Starts a side chat or a fork from an answer's fork point (an event seq); `None`: answers have no
    /// "from here" buttons.
    pub fork: Option<Rc<dyn Fn(u64, cove_proto::ChildKind)>>,
}

/// What a chat shows and does.
pub(crate) struct ChatProps {
    pub cx: Cx,
    pub turns: Rc<dyn Fn() -> Vec<Turn>>,
    pub busy: Rc<dyn Fn() -> bool>,
    /// Prompts on their way to the host, oldest first: after the thread, or above the composer while a turn runs
    /// (the host queues them).
    pub sending: Rc<dyn Fn() -> Vec<Outgoing>>,
    /// Stop was pressed and the host has not answered yet.
    pub stopping: Rc<dyn Fn() -> bool>,
    pub actions: ChatActions,
    pub draft: Signal<String>,
    /// The host's queue as `(id, text)`; `on_queue` gets the list after the user removes one.
    pub queue: Rc<dyn Fn() -> Vec<(String, String)>>,
    pub on_queue: Callback<Vec<(String, String)>>,
    /// Whether the host can send a queued prompt into the running turn; `on_steer` does, with its id.
    pub can_steer: Rc<dyn Fn() -> bool>,
    pub on_steer: Callback<String>,
    pub todos: Rc<dyn Fn() -> Vec<Todo>>,
    /// The permission modes as `(value, label)`.
    pub modes: Vec<(String, String)>,
    pub mode: Rc<dyn Fn() -> String>,
    pub on_mode: Callback<String>,
    /// `None`: the composer has no Attach button.
    pub on_pick_files: Option<Callback<()>>,
    /// ⌘V in the composer: attaches the clipboard's image when it holds one; `true` when it did (the paste is
    /// then taken, else the text is pasted).
    pub on_paste: Rc<dyn Fn() -> bool>,
    /// The thread's own top row, which the side panel's top row continues beside it.
    pub header: Slot,
    pub before_thread: Slot,
    pub banner: Slot,
    /// In the composer's toolbar after Attach: the model and effort pickers, glyphs only while the flag holds.
    pub settings: Rc<dyn Fn(Computed<bool>) -> Element>,
    /// Inside the composer above the text, while `has_attachments` holds.
    pub attachments: Slot,
    pub has_attachments: Rc<dyn Fn() -> bool>,
    /// Set to hand the composer the keyboard focus, now or as it shows; the composer clears it as it takes it.
    pub focus_request: Signal<bool>,
    pub side_panel: Slot,
    pub side: Rc<dyn Fn() -> Side>,
    pub placeholder: String,
    pub queue_placeholder: String,
    pub empty_title: String,
    pub empty_description: String,
}

/// When the side panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Closed,
    /// Beside the chat when the chat is at least `SIDE_ROOM` wide, else not at all.
    IfRoom,
    /// Beside the chat when it is at least `SIDE_ROOM` wide, else in its place.
    Always,
}

/// The narrowest chat that shows the side panel beside the thread: at 30 % the panel gets 180 px, enough for its
/// labels and a folder path to wrap at word ends.
const SIDE_ROOM: f32 = 600.0;

/// What the chat area shows: the thread alone, the thread beside the side panel, or the side panel alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Thread,
    Both,
    Panel,
}

/// What the chat area shows for `side` when it has room (or not) for the panel beside the thread.
fn shown(side: Side, room: bool) -> Shown {
    match (side, room) {
        (Side::Closed, _) | (Side::IfRoom, false) => Shown::Thread,
        (Side::IfRoom | Side::Always, true) => Shown::Both,
        (Side::Always, false) => Shown::Panel,
    }
}

/// The chat, beside its side panel while that is open and there is room for both.
pub(crate) fn chat(p: ChatProps) -> Element {
    let side = p.side_panel.clone();
    let wanted = p.side.clone();
    let p = Rc::new(p);
    // Unknown until the first layout: the thread alone, the one view that fits any width.
    let room = Signal::new(false);
    div()
        .named("chat")
        .width(pct(100.0))
        .height(pct(100.0))
        .overflow(Overflow::Hidden)
        .on_measured(move |placed| {
            let fits = placed.bounds.width >= SIDE_ROOM;
            if room.get_untracked() != fits {
                room.set(fits);
            }
        })
        .child(dynamic_view(
            move || shown(wanted(), room.get()),
            move |shown: &Shown| {
                let p = p.clone();
                match shown {
                    Shown::Thread => return surface(p),
                    Shown::Panel => {
                        return div()
                            .named("chat-side")
                            .size(pct(100.0))
                            .child(side())
                            .into_element();
                    }
                    Shown::Both => {}
                }
                let side = side.clone();
                resizable_panel_group(
                    gui::Bind::default_value(vec![70.0, 30.0]),
                    ResizableOptions::default(),
                    move |cx| {
                        cx.group(
                            |d| d,
                            [
                                cx.panel(0, PanelConstraints::default(), surface(p.clone())),
                                cx.handle(0, false, false),
                                cx.panel(
                                    1,
                                    PanelConstraints::default(),
                                    div().named("chat-side").height(pct(100.0)).child(side()),
                                ),
                            ],
                        )
                    },
                )
                .into_element()
            },
        ))
        .into_element()
}

/// The thread, the dock and the composer.
fn surface(p: Rc<ChatProps>) -> Element {
    let t = theme();
    let busy = {
        let f = p.busy.clone();
        Computed::new(move || f())
    };
    let sending = {
        let f = p.sending.clone();
        Computed::new(move || f())
    };
    let turns = {
        let f = p.turns.clone();
        Computed::new(move || {
            let mut all = f();
            if !busy.get() {
                all.extend(sending.with(|v| v.iter().map(sending_turn).collect::<Vec<_>>()));
            }
            all
        })
    };
    // The answer the user stopped: it says "Stopped".
    let stopped = Signal::new(None::<String>);
    let stop: Rc<dyn Fn() -> bool> = {
        let f = p.actions.stop.clone();
        Rc::new(move || {
            if !busy.get_untracked() {
                return false;
            }
            stopped.set(turns.with_untracked(|t| {
                t.last()
                    .filter(|t| t.role == Role::Assistant)
                    .map(|t| t.key.clone())
            }));
            f();
            true
        })
    };
    let bottom = column(8.0)
        .named("chat-bottom")
        .width(pct(100.0))
        .max_width(COLUMN)
        .margin_x(Length::Auto)
        .padding_x(16.0)
        .padding_bottom(|| crate::app::bottom_gap(12.0))
        .child(dock(&p, busy, sending))
        .child(composer(&p, busy, stop, stopped));
    column(0.0)
        .named("chat-surface")
        .height(pct(100.0))
        .background(t.background)
        .text_color(t.foreground)
        .child((p.header)())
        .child((p.before_thread)())
        .child(thread(p.clone(), turns, stopped))
        .child(bottom)
        .into_element()
}

/// The turns in a scroller that follows the end while the reader is there; the empty state while there are none.
fn thread(
    p: Rc<ChatProps>,
    turns: Computed<Vec<Turn>>,
    stopped: Signal<Option<String>>,
) -> Element {
    let (title, description) = (p.empty_title.clone(), p.empty_description.clone());
    let body = message_scroller_provider(
        MessageScrollerProps::default().auto_scroll(true),
        move |state| {
            let state = state.clone();
            let p = p.clone();
            show(
                move || turns.with(Vec::is_empty),
                move || {
                    column(4.0)
                        .height(pct(100.0))
                        .justify_content(Justify::End)
                        .align_items(Align::Center)
                        .padding(24.0)
                        .child(text(title.clone()).font_weight(600))
                        .child(text(description.clone()).text_color(theme().muted_foreground))
                },
            )
            .or_else(move || {
                let p = p.clone();
                message_scroller()
                    .child(
                        state
                            .viewport(
                                move || turns.get(),
                                |turn: &Turn| (turn.key.as_str(), false),
                                move |_, turn| {
                                    div()
                                        .width(pct(100.0))
                                        .max_width(COLUMN)
                                        .margin_x(Length::Auto)
                                        .padding_x(16.0)
                                        .child(turn_view(&p, turn, stopped))
                                },
                            )
                            .gap(16.0)
                            .viewport(|v| v.padding_top(16.0).padding_bottom(8.0)),
                    )
                    .child(state.button(MessageScrollerDirection::End))
            })
        },
    );
    div()
        .named("chat-thread")
        .display(Display::Flex)
        .flex_direction(FlexDirection::Column)
        .flex_grow(1.0)
        .min_height(0.0)
        .child(body)
        .into_element()
}

/// One turn. A prompt shows with Edit under it. An answer shows its parts, each kept by its key, and its footer says
/// how long it worked, with Copy and Retry. While it runs, the footer counts the time.
fn turn_view(p: &ChatProps, turn: Computed<Turn>, stopped: Signal<Option<String>>) -> Element {
    // A role and a key are the turn's for its whole life under its key.
    let (role, key) = gui::untrack(|| turn.with(|t| (t.role, t.key.clone())));
    let live = Computed::new(move || turn.with(|t| t.live));
    let shown = Computed::new(move || turn.with(|t| t.parts.clone()));
    let parts = parts_view(p.cx.clone(), shown, live);
    let sending = gui::untrack(|| turn.with(|t| t.sending.clone()));
    let footer = match (role, &sending) {
        (Role::User, Some(o)) => sending_caption(o)
            .justify_content(Justify::End)
            .into_element(),
        (Role::User, None) => Element::Empty,
        (Role::Assistant, _) => answer_footer(p, turn, key, stopped),
    };
    let parts = match sending {
        Some(_) => div().opacity(0.6).child(parts).into_element(),
        None => parts,
    };
    column(if role == Role::User { 2.0 } else { 4.0 })
        .child(parts)
        .child(footer)
        .into_element()
}

/// `parts`, each kept by its key and drawn again only when it changes.
fn parts_view(cx: Cx, parts: Computed<Vec<Part>>, live: Computed<bool>) -> Element {
    each(
        move || parts.get(),
        |part: &Part| part.key().to_owned(),
        move |r| {
            let cx = cx.clone();
            dynamic_view(
                move || (r.item(), live.get()),
                move |(part, live): &(Part, bool)| {
                    let cx = Cx {
                        live: *live,
                        ..cx.clone()
                    };
                    part_view(&cx, part)
                },
            )
        },
    )
    .into_element()
}

/// A part: the latest thought, open; an item as cove draws it; or a run of steps grouped into one row
/// that opens to them.
fn part_view(cx: &Cx, part: &Part) -> Element {
    match part {
        Part::One {
            key,
            item,
            stand: stand @ (Stand::Open | Stand::Writing),
        } => match item.as_ref() {
            Item::Thinking { text } => thought(
                cx,
                &format!("latest/{key}"),
                text,
                true,
                *stand == Stand::Writing,
            ),
            other => item_view(cx, key, other),
        },
        Part::One { key, item, .. } => item_view(cx, key, item),
        Part::Run { key, steps } => {
            let s = Step {
                glyph: Icon::Layers,
                label: run_title(steps),
                detail: String::new(),
                loading: run_state(steps, cx.live) == RunState::Running,
                failed: false,
                open_by_default: false,
            };
            let (inner, steps, prefix) = (cx.clone(), steps.clone(), key.clone());
            let body: Rc<dyn Fn() -> Element> = Rc::new(move || {
                column(0.0)
                    .children(
                        steps
                            .iter()
                            .map(|t| item_view(&inner, &format!("{prefix}/{}", step_key(t)), t)),
                    )
                    .into_element()
            });
            step(cx, key, s, Some(RUN_MAX_HEIGHT), None, Some(body))
        }
    }
}

/// A step's name inside a run: a tool call by its id, a thought by its words' length.
fn step_key(item: &Item) -> String {
    match item {
        Item::Tool { id, .. } => id.clone(),
        Item::Thinking { text } => format!("thinking-{}", text.len()),
        _ => String::new(),
    }
}

/// The current time in unix seconds, moving on every second while the caller is mounted.
fn ticking_now() -> Signal<i64> {
    fn tick(now: Signal<i64>) {
        now.set(crate::app::now_unix());
        gui::clock::after(std::time::Duration::from_secs(1), move || tick(now));
    }
    let now = Signal::new(crate::app::now_unix());
    tick(now);
    now
}

/// How long a prompt may wait for its host before its caption says it is still waiting.
const SLOW_SECS: i64 = 5;

/// A spinner and where prompt `o` stands: sending, then still waiting for its host after `SLOW_SECS`, counting.
fn sending_caption(o: &Outgoing) -> gui::Div {
    let (since, to) = (o.since, o.to.clone());
    let now = ticking_now();
    row(6.0)
        .named("chat-sending")
        .text_color(theme().muted_foreground)
        .child(spinner().size(12.0))
        .child(
            text_bound(move || {
                let waited = now.get().saturating_sub(since);
                if waited < SLOW_SECS {
                    "Sending…".to_owned()
                } else {
                    format!("Still waiting for {to} · {}", duration(waited))
                }
            })
            .text_size(12.0),
        )
}

/// Under an answer. While it runs: a spinner and how long it has worked so far. Once finished: Copy, Retry, how
/// long it worked and its cost. "Stopped" under the one the user stopped.
fn answer_footer(
    p: &ChatProps,
    turn: Computed<Turn>,
    key: String,
    stopped: Signal<Option<String>>,
) -> Element {
    let retry = p.actions.retry.clone();
    let fork = p.actions.fork.clone();
    let k = key.clone();
    column(2.0)
        .child(show(
            move || turn.with(|t| t.live),
            move || {
                let now = ticking_now();
                row(12.0)
                    .named("chat-working")
                    .height(24.0)
                    .text_color(theme().muted_foreground)
                    .child(spinner().size(14.0).text_color(theme().foreground))
                    .child(
                        text_bound(move || {
                            turn.with(|t| t.started)
                                .map(|at| duration(now.get().saturating_sub(at)))
                                .unwrap_or_default()
                        })
                        .text_size(13.0),
                    )
            },
        ))
        .child(show(
            move || turn.with(|t| !t.live && !turn_text(t).is_empty()),
            move || {
                let (retry, fork, k) = (retry.clone(), fork.clone(), k.clone());
                row(2.0)
                    .text_color(theme().muted_foreground)
                    .child(quiet_icon("chat-copy", "Copy", Icon::Copy, move || {
                        let words = turn.with_untracked(turn_text);
                        gui::clipboard::write(
                            words,
                            (),
                            gui::port(|_: (gui::clipboard::Wrote, ())| {}),
                        );
                    }))
                    .child(match retry {
                        Some(retry) => {
                            quiet_icon("chat-retry", "Retry", Icon::RefreshCw, move || {
                                retry(k.clone());
                            })
                            .into_element()
                        }
                        None => Element::Empty,
                    })
                    .child(match (fork, turn.with_untracked(|t| t.fork_at)) {
                        (Some(fork), Some(at)) => {
                            let side = fork.clone();
                            row(2.0)
                                .child(quiet_icon(
                                    "chat-side-chat",
                                    "Side chat from here",
                                    Icon::MessageCircleDashed,
                                    move || side(at, cove_proto::ChildKind::SideChat),
                                ))
                                .child(quiet_icon(
                                    "chat-fork",
                                    "Fork from here",
                                    Icon::GitBranch,
                                    move || fork(at, cove_proto::ChildKind::Fork),
                                ))
                                .into_element()
                        }
                        _ => Element::Empty,
                    })
                    .child({
                        // How long it worked; hovered, what it cost.
                        let hovered = Signal::new(false);
                        text_bound(move || {
                            turn.with(|t| {
                                let worked = t.started.zip(t.ended).map(|(a, b)| {
                                    format!("Worked for {}", duration(b.saturating_sub(a)))
                                });
                                let cost = t.cost.map(|c| format!("Cost ${c:.2}"));
                                if hovered.get() {
                                    cost.or(worked)
                                } else {
                                    worked.or(cost)
                                }
                                .unwrap_or_default()
                            })
                        })
                        .padding_left(4.0)
                        .text_size(13.0)
                        .on_hover(move |on| hovered.set(on))
                    })
            },
        ))
        .child(show(
            move || stopped.get().as_deref() == Some(key.as_str()),
            || {
                text("Stopped")
                    .text_size(12.0)
                    .text_color(theme().muted_foreground)
            },
        ))
        .into_element()
}

/// A small ghost icon button, called `label`.
fn quiet_icon(
    name: &'static str,
    label: &'static str,
    glyph: Icon,
    f: impl Fn() + 'static,
) -> Button {
    button(ButtonVariant::Ghost, ButtonSize::IconSm)
        .named(name)
        .aria_label(label)
        .child(icon(glyph).size(14.0))
        .on_click(move |_| f())
}

/// Above the composer: cove's banner, Claude's latest todo list, the queue, and while a turn runs, the prompts on
/// their way to join the queue.
fn dock(p: &ChatProps, busy: Computed<bool>, sending: Computed<Vec<Outgoing>>) -> Element {
    let todos = p.todos.clone();
    let queue = p.queue.clone();
    let listed = queue.clone();
    let on_queue = p.on_queue.clone();
    let (can_steer, on_steer) = (p.can_steer.clone(), p.on_steer.clone());
    column(8.0)
        .child((p.banner)())
        .child(dynamic_view(
            move || todos(),
            |list: &Vec<Todo>| todo_list(list),
        ))
        .child(each(
            move || listed(),
            |(id, _): &(String, String)| id.clone(),
            move |r| {
                let (queue, on_queue) = (queue.clone(), on_queue.clone());
                let (can_steer, on_steer) = (can_steer.clone(), on_steer.clone());
                dynamic_view(
                    move || (r.item(), can_steer()),
                    move |((id, words), steer): &((String, String), bool)| {
                        let (queue, on_queue) = (queue.clone(), on_queue.clone());
                        let (on_steer, sent) = (on_steer.clone(), id.clone());
                        let id = id.clone();
                        queued(
                            words,
                            steer.then_some(move || {
                                on_steer.call(sent.clone());
                            }),
                            move || {
                                on_queue
                                    .call(queue().into_iter().filter(|(q, _)| *q != id).collect());
                            },
                        )
                    },
                )
            },
        ))
        .child(each(
            move || {
                if busy.get() {
                    sending.get()
                } else {
                    Vec::new()
                }
            },
            |o: &Outgoing| o.id,
            move |r| dynamic_view(move || r.item(), joining_queue),
        ))
        .into_element()
}

/// A prompt on its way to join the queue, dimmed, with where it stands.
fn joining_queue(o: &Outgoing) -> Element {
    let t = theme();
    row(8.0)
        .named("chat-joining")
        .padding_x(10.0)
        .padding_y(6.0)
        .radius(8.0)
        .background(t.muted)
        .child(
            text(o.text.split_whitespace().collect::<Vec<_>>().join(" "))
                .line_clamp(2)
                .flex_grow(1.0)
                .min_width(0.0)
                .text_color(t.muted_foreground),
        )
        .child(sending_caption(o).flex_shrink(0.0))
        .into_element()
}

/// Claude's todos: done, in progress (by its active form), not started. Nothing when there are none.
fn todo_list(list: &[Todo]) -> Element {
    if list.is_empty() {
        return Element::Empty;
    }
    trace()
        .named("chat-todos")
        .children(list.iter().map(|todo| {
            let (glyph, status) = match todo.state {
                TodoState::Done => (Icon::CircleCheck, None),
                TodoState::Active => (Icon::CircleDot, Some(TraceStatus::Running)),
                TodoState::Pending => (Icon::Circle, Some(TraceStatus::Pending)),
            };
            trace_line(status)
                .child(trace_icon(icon(glyph)))
                .child(trace_title(todo.text.clone()))
        }))
        .into_element()
}

/// A queued prompt, with Send now (when the host can) and the X that takes it out of the queue.
fn queued(words: &str, steer: Option<impl Fn() + 'static>, remove: impl Fn() + 'static) -> Element {
    let t = theme();
    row(8.0)
        .named("chat-queued")
        .padding_x(10.0)
        .padding_y(6.0)
        .radius(8.0)
        .background(t.muted)
        .child(badge(BadgeVariant::Outline).child(text("Queued")))
        .child(
            // Its lines run together, up to two rows of the width there is.
            text(words.split_whitespace().collect::<Vec<_>>().join(" "))
                .line_clamp(2)
                .flex_grow(1.0)
                .min_width(0.0),
        )
        .when_some(steer, |r, steer| {
            r.child(tooltip(
                quiet_icon("chat-steer", "Send now", Icon::ArrowUp, steer),
                text("Send now"),
            ))
        })
        .child(quiet_icon(
            "chat-unqueue",
            "Remove from queue",
            Icon::X,
            remove,
        ))
        .into_element()
}

/// ⌘V.
fn is_paste(e: &KeyEvent) -> bool {
    e.modifiers.primary()
        && !e.modifiers.shift
        && matches!(&e.key, Key::Character(c) if c.eq_ignore_ascii_case("v"))
}

/// The mode after `current` in `modes`, wrapping.
fn next_mode(modes: &[(String, String)], current: &str) -> Option<String> {
    let at = modes.iter().position(|(v, _)| v == current)?;
    modes
        .get(at.saturating_add(1))
        .or_else(|| modes.first())
        .map(|(v, _)| v.clone())
}

/// The composer: its attachments over the draft, then Attach, the settings, the permission mode and Send
/// or Stop. Enter sends in any status (the host queues a prompt sent during a turn); Shift+Enter breaks
/// the line; nothing is sent while an input method composes. Escape on an empty draft stops the turn; Shift+Tab
/// moves to the next mode; ⌘V attaches the clipboard's image.
fn composer(
    p: &ChatProps,
    busy: Computed<bool>,
    stop: Rc<dyn Fn() -> bool>,
    stopped: Signal<Option<String>>,
) -> Element {
    let t = theme();
    let field = TextField::new("");
    let draft = p.draft;
    gui::on_mounted(move || field.set_text(draft.get_untracked()));
    let request = p.focus_request;
    gui::Effect::new(move || {
        if request.get() {
            request.set(false);
            field.focus.focus();
        }
    });
    let _kept = gui::watch(
        move || field.text(),
        move |words, _| draft.set(words.clone()),
    );
    let composing = move || field.edit.with_untracked(|e| e.preedit().is_some());
    let words = move || field.edit.with_untracked(|e| e.text().to_owned());
    let send: Rc<dyn Fn()> = {
        let f = p.actions.send.clone();
        Rc::new(move || {
            if composing() {
                return;
            }
            if f(words()) {
                field.set_text("");
                stopped.set(None);
            }
        })
    };
    let (placeholder, queued) = (p.placeholder.clone(), p.queue_placeholder.clone());
    let (modes, mode, on_mode) = (p.modes.clone(), p.mode.clone(), p.on_mode.clone());
    let (key_modes, key_mode, key_on_mode) = (modes.clone(), mode.clone(), on_mode.clone());
    let (key_stop, key_send, paste) = (stop.clone(), send.clone(), p.on_paste.clone());
    let stopping = p.stopping.clone();
    let area = gui::text_input(&field)
        .multiline()
        .named("chat-input")
        .placeholder(move || {
            if busy.get() {
                queued.clone()
            } else {
                placeholder.clone()
            }
        })
        .placeholder_color(Some(t.muted_foreground))
        .width(pct(100.0))
        .min_height(48.0)
        .max_height(|| gui::environment::window_size().map_or(320.0, |(_, h)| (h * 0.4).max(48.0)))
        .padding_x(14.0)
        .padding_top(12.0)
        .padding_bottom(4.0)
        .text_size(15.0)
        .line_height(LineHeight::Px(24.0))
        .on_key_down(move |ev| {
            if composing() {
                // Enter picks the input method's candidate: it neither sends nor breaks the line.
                return ev.is(NamedKey::Enter);
            }
            if ev.is(NamedKey::Enter) && !ev.modifiers.shift && !ev.modifiers.alt {
                key_send();
                return true;
            }
            if ev.is(NamedKey::Escape) && words().trim().is_empty() {
                return key_stop();
            }
            if is_paste(ev) && paste() {
                return true;
            }
            if ev.is(NamedKey::Tab) && ev.modifiers.shift {
                if let Some(next) = next_mode(&key_modes, &key_mode()) {
                    key_on_mode.call(next);
                }
                return true;
            }
            false
        });
    let (attachments, has_attachments) = (p.attachments.clone(), p.has_attachments.clone());
    let pick = p.on_pick_files.clone();
    let settings = p.settings.clone();
    // The composer's width comes from its pane, never from the toolbar, so this cannot flip back and forth.
    let width = Signal::new(f32::INFINITY);
    let compact = Computed::new(move || width.get() < COMPOSER_COMPACT);
    // In a narrow pane its controls wrap onto a second line rather than run out of the composer.
    let toolbar = row(2.0)
        .flex_wrap(true)
        .row_gap(2.0)
        .padding_x(6.0)
        .padding_bottom(6.0)
        .child(match pick {
            Some(pick) => button(ButtonVariant::Ghost, ButtonSize::IconSm)
                .named("chat-attach")
                .aria_label("Attach images")
                .child(icon(Icon::Plus).size(16.0))
                .on_click(move |_| {
                    pick.call(());
                })
                .into_element(),
            None => Element::Empty,
        })
        .child(settings(compact))
        .child(if modes.is_empty() {
            Element::Empty
        } else {
            quiet_select(
                Icon::ShieldAlert,
                "Mode",
                vec![(None, modes)],
                false,
                compact,
                move || mode(),
                move |v| {
                    on_mode.call(v.to_owned());
                },
            )
            .into_element()
        })
        .child(
            // Send stays at the right end, of the first line or of the line it wraps onto.
            row(2.0)
                .flex_grow(1.0)
                .justify_content(Justify::End)
                .child(dynamic_view(
                    move || (busy.get(), stopping()),
                    move |(busy, stopping): &(bool, bool)| {
                        let (stop, send) = (stop.clone(), send.clone());
                        if *busy && *stopping {
                            button(ButtonVariant::Default, ButtonSize::IconSm)
                                .named("chat-stop")
                                .aria_label("Stopping")
                                .disabled(true)
                                .child(spinner().size(14.0))
                                .into_element()
                        } else if *busy {
                            button(ButtonVariant::Default, ButtonSize::IconSm)
                                .named("chat-stop")
                                .aria_label("Stop")
                                .child(icon(Icon::Square).size(14.0))
                                .on_click(move |_| {
                                    stop();
                                })
                                .into_element()
                        } else {
                            button(ButtonVariant::Default, ButtonSize::IconSm)
                                .named("chat-send")
                                .aria_label("Send")
                                .child(icon(Icon::ArrowUp).size(16.0))
                                .on_click(move |_| send())
                                .into_element()
                        }
                    },
                )),
        );
    let focused = field.focus;
    column(0.0)
        .named("chat-composer")
        .on_measured(move |placed| {
            if width.get_untracked() != placed.bounds.width {
                width.set(placed.bounds.width);
            }
        })
        .radius(12.0)
        .border(1.0)
        .border_color(move || {
            if focused.is_focused() {
                t.ring
            } else {
                t.border
            }
        })
        .background(t.card)
        .child(show(
            move || has_attachments(),
            move || div().padding_x(12.0).padding_top(10.0).child(attachments()),
        ))
        .child(area)
        .child(toolbar)
        .into_element()
}

#[cfg(test)]
mod mock {
    use std::rc::Rc;

    use gui::component::{dynamic_view, show};
    use gui::prelude::*;
    use gui::{Element, Icon, Signal, div, icon, text, text_bound};
    use shadcn::{
        ButtonSize, ButtonVariant, MenuItem, button, dropdown_menu, dropdown_menu_content,
        dropdown_menu_item, dropdown_menu_label, dropdown_menu_separator, dropdown_menu_trigger,
        spinner, theme,
    };

    use crate::app::{column, row};

    const MODELS: [(&str, &str); 4] = [
        ("Opus 5.5", "Most capable"),
        ("Fable 5.2", "Deep reasoning"),
        ("Sonnet 5.5", "Balanced"),
        ("Haiku 5.5", "Fastest"),
    ];

    /// One kept answer: its words, the model that wrote it, and whether it was a new take of the same model.
    #[derive(Clone, PartialEq)]
    struct Version {
        head: String,
        words: String,
        model: String,
        take: bool,
        /// Written once the labeled `settled` signal reaches this number.
        ticket: u32,
    }

    type Retry = Rc<dyn Fn(String, bool)>;

    /// The retry button with its menu: a new take from the model on screen, or one of the host's models.
    fn retry_menu(current: &str, retry: Retry) -> Element {
        let same = (retry.clone(), current.to_owned());
        let list = MODELS.into_iter().map(move |(model, note)| {
            let retry = retry.clone();
            dropdown_menu_item(model, MenuItem::default())
                .on_select(move |_| retry(model.to_owned(), false))
                .child(
                    row(8.0)
                        .width(pct(100.0))
                        .child(text(model).text_size(14.0).flex_grow(1.0))
                        .child(
                            text(note)
                                .text_size(12.0)
                                .text_color(theme().muted_foreground),
                        )
                        .child(div().width(16.0).child(if model == current {
                            icon(Icon::Check).size(14.0).into_element()
                        } else {
                            div().into_element()
                        })),
                )
        });
        dropdown_menu()
            .child(dropdown_menu_trigger(
                button(ButtonVariant::Ghost, ButtonSize::Sm)
                    .named("retry")
                    .padding_x(6.0)
                    .child(
                        row(2.0)
                            .child(icon(Icon::RotateCcw).size(14.0))
                            .child(icon(Icon::ChevronDown).size(12.0)),
                    ),
            ))
            .child(
                dropdown_menu_content()
                    .width(256.0)
                    .child(
                        dropdown_menu_item("same", MenuItem::default())
                            .on_select(move |_| (same.0)(same.1.clone(), true))
                            .child(
                                row(8.0)
                                    .align_items(Align::Start)
                                    .child(icon(Icon::RefreshCw).size(14.0).margin_top(3.0))
                                    .child(
                                        column(2.0)
                                            .child(text("Same model, new take").text_size(14.0))
                                            .child(
                                                text(format!("Another take from {current}"))
                                                    .text_size(12.0)
                                                    .text_color(theme().muted_foreground),
                                            ),
                                    ),
                            ),
                    )
                    .child(dropdown_menu_separator())
                    .child(
                        dropdown_menu_label("Retry with", false)
                            .text_size(12.0)
                            .text_color(theme().muted_foreground),
                    )
                    .children(list),
            )
            .into_element()
    }

    fn chevron(name: &'static str, glyph: Icon, f: impl Fn() + 'static) -> Element {
        button(ButtonVariant::Ghost, ButtonSize::IconSm)
            .named(name)
            .child(icon(glyph).size(14.0))
            .on_click(move |_| f())
            .into_element()
    }

    /// A prompt and its answer, with every version kept and a switcher between them.
    fn demo() -> Element {
        const FULL: [&str; 3] = [
            "Field notes now work without a signal: everything you write offline is kept on the device and syncs the moment you are back online.",
            "Offline mode is here: write anywhere, and your notes sync on their own when the signal comes back, with conflicts kept side by side.",
            "Notes no longer need a connection. Write offline; cove keeps it on the device and syncs it the moment you reconnect.",
        ];
        let versions = Signal::new(vec![Version {
            head: String::new(),
            words: FULL[0].to_owned(),
            model: "Sonnet 5.5".to_owned(),
            take: false,
            ticket: 0,
        }]);
        let index = Signal::new(0usize);
        // The test plays a version's end by writing this signal (`set settled N`).
        let settled = Signal::labeled("settled", 0u32);
        let shown = move || versions.with(|v| v.get(index.get()).cloned());
        let writing = move |v: &Version| v.ticket > settled.get();
        let retry: Retry = Rc::new(move |model: String, take: bool| {
            let n = versions.with_untracked(Vec::len);
            let full = FULL[n % FULL.len()].to_owned();
            let head: String = full.split(' ').take(5).collect::<Vec<_>>().join(" ");
            let ticket = u32::try_from(n).unwrap_or(u32::MAX);
            versions.update(|v| {
                v.push(Version {
                    head,
                    words: full,
                    model,
                    take,
                    ticket,
                });
            });
            index.set(n);
        });
        let pending = move || shown().is_some_and(|v| writing(&v));
        column(12.0)
            .width(620.0)
            .child(
                row(0.0).justify_content(Justify::End).child(
                    div()
                        .padding_x(14.0)
                        .padding_y(8.0)
                        .radius(12.0)
                        .background(theme().muted)
                        .child(
                            text("Write the release note for offline mode in two sentences.")
                                .text_size(14.0)
                                .text_color(theme().foreground),
                        ),
                ),
            )
            .child(
                text_bound(move || {
                    shown()
                        .map(|v| if writing(&v) { v.head } else { v.words })
                        .unwrap_or_default()
                })
                .text_size(14.0)
                .text_color(theme().foreground),
            )
            .child(
                row(2.0)
                    .height(28.0)
                    .text_color(theme().muted_foreground)
                    .child(show(
                        move || !pending(),
                        move || {
                            let retry = retry.clone();
                            row(2.0)
                                .child(
                                    button(ButtonVariant::Ghost, ButtonSize::IconSm)
                                        .child(icon(Icon::Copy).size(14.0)),
                                )
                                .child(dynamic_view(
                                    move || shown().map(|v| v.model).unwrap_or_default(),
                                    move |model: &String| retry_menu(model, retry.clone()),
                                ))
                        },
                    ))
                    .child(show(
                        move || versions.with(Vec::len) > 1,
                        move || {
                            row(0.0)
                                .child(chevron("prev", Icon::ChevronLeft, move || {
                                    index.update(|i| *i = i.saturating_sub(1));
                                }))
                                .child(
                                    text_bound(move || {
                                        format!("{} / {}", index.get() + 1, versions.with(Vec::len))
                                    })
                                    .text_size(12.0),
                                )
                                .child(chevron("next", Icon::ChevronRight, move || {
                                    let last = versions.with_untracked(Vec::len).saturating_sub(1);
                                    index.update(|i| *i = (*i + 1).min(last));
                                }))
                        },
                    ))
                    .child(show(pending, || spinner().size(12.0).margin_left(4.0)))
                    .child(
                        text_bound(move || match shown() {
                            Some(v) if writing(&v) => format!("Writing with {}", v.model),
                            Some(v) if v.take => format!("{} · new take", v.model),
                            Some(v) => v.model,
                            None => String::new(),
                        })
                        .padding_left(4.0)
                        .text_size(12.0),
                    ),
            )
            .into_element()
    }

    /// Plays the retry menu (open, a new take, another model, switching back) into numbered PNGs under
    /// `target/mock-retry/`, one per 100 ms: `cargo test -p cove mock_retry_with_model -- --ignored`.
    #[test]
    #[ignore = "development aid: writes pictures"]
    fn mock_retry_with_model() {
        let component = || {
            gui::component::once::component(|| {
                let mut th = shadcn::Theme::default();
                th.scheme = shadcn::Scheme::Dark;
                shadcn::install(th, shadcn::VEGA);
                div()
                    .width(pct(100.0))
                    .height(pct(100.0))
                    .background(theme().background)
                    .padding(40.0)
                    .child(demo())
            })
            .into_element()
        };
        let scenario = gui::app::Scenario::measuring(component, 720, 520, 2.0).unwrap();
        let mut s = gui::devtools::Session::new(scenario).unwrap();
        let _ = std::fs::create_dir_all("target/mock-retry");
        let mut n = 0;
        let mut shot = |s: &mut gui::devtools::Session, ms: u32| {
            for _ in 0..(ms / 100).max(1) {
                s.run(&format!("screenshot target/mock-retry/{n:04}.png"))
                    .unwrap();
                n += 1;
                s.run("wait 100").unwrap();
            }
        };
        s.run("motion play").unwrap();
        shot(&mut s, 1000);
        s.run("hover #retry").unwrap();
        shot(&mut s, 600);
        s.run("click #retry").unwrap();
        shot(&mut s, 1200);
        s.run("hover \"Same model, new take\"").unwrap();
        shot(&mut s, 800);
        s.run("click \"Same model, new take\"").unwrap();
        shot(&mut s, 1600);
        s.run("set settled 1").unwrap();
        shot(&mut s, 1200);
        s.run("click #retry").unwrap();
        shot(&mut s, 900);
        s.run("hover \"Opus 5.5\"").unwrap();
        shot(&mut s, 800);
        s.run("click \"Opus 5.5\"").unwrap();
        shot(&mut s, 1600);
        s.run("set settled 2").unwrap();
        shot(&mut s, 1200);
        s.run("click #prev").unwrap();
        shot(&mut s, 1200);
        s.run("click #prev").unwrap();
        shot(&mut s, 1500);
        println!("{n} frames");
    }
}
