//! The Context tab of a session's side panel: what fills its context window, as its CLI counts it. A bar of
//! the window's parts, then each category, which unfolds into its items.
use std::collections::BTreeSet;

use cove_proto::{ContextCategory, ContextDetail, ContextItem, SessionStatus};
use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Color, Computed, Element, Icon, Signal, div, icon, text};
use shadcn::{ButtonSize, ButtonVariant, button, theme, tooltip};

use crate::app::{App, Pane, column, row, send};
use crate::conversation::status_of;
use crate::net::Cmd;
use crate::present;

/// The bar's and legend's colours: every request's share, the conversation's, the autocompact buffer, free room.
const EVERY_REQUEST: u32 = 0xd4d4d8;
const CONVERSATION: u32 = 0x34d399;
const AUTOCOMPACT: u32 = 0x52525b;
const FREE: u32 = 0x27272a;

/// Items an open category lists before "N more".
const FIRST_ITEMS: usize = 10;

/// The tab: asks the host for the detail as it shows, when another session opens here, and as a turn starts
/// or ends; Refresh asks again.
pub(crate) fn context_tab(app: App, pane: Pane) -> Element {
    let s = app.s;
    let running = Computed::new(move || status_of(s, pane) == Some(SessionStatus::Running));
    let fetch_app = app.clone();
    gui::Effect::new(move || {
        let _ = running.get();
        fetch(&fetch_app, pane.open.get());
    });
    // Category ids that are open, and those that list all their items.
    let open = Signal::new(BTreeSet::<String>::new());
    let all = Signal::new(BTreeSet::<String>::new());
    column(2.0)
        .named("context-tab")
        .child(dynamic_view(
            move || (pane.context_detail.get(), status_of(s, pane)),
            move |(detail, status): &(
                Option<Result<ContextDetail, String>>,
                Option<SessionStatus>,
            )| {
                match detail {
                    None => message(&app, pane, "Counting…"),
                    Some(Err(e)) => message(&app, pane, e),
                    Some(Ok(d)) => detail_view(&app, pane, d, *status, open, all),
                }
            },
        ))
        .into_element()
}

/// Asks the host of session `open` what fills its context.
fn fetch(app: &App, open: Option<(String, cove_proto::SessionId)>) {
    if let Some((host, session)) = open {
        send(app, Cmd::GetContextDetail { host, session });
    }
}

/// Refresh, which asks the host again.
fn refresh(app: &App, pane: Pane) -> Element {
    let app = app.clone();
    tooltip(
        button(ButtonVariant::Ghost, ButtonSize::IconSm)
            .named("context-refresh")
            .aria_label("Refresh")
            .child(icon(Icon::RefreshCw).size(12.0))
            .on_click(move |_| fetch(&app, pane.open.get_untracked())),
        text("Refresh"),
    )
    .into_element()
}

/// No detail to show: why, with Refresh.
fn message(app: &App, pane: Pane, words: &str) -> Element {
    row(8.0)
        .child(
            text(words.to_owned())
                .text_size(12.0)
                .text_color(theme().muted_foreground)
                .flex_grow(1.0)
                .min_width(0.0),
        )
        .child(refresh(app, pane))
        .into_element()
}

/// The header with the bar and legend, then the three sections.
fn detail_view(
    app: &App,
    pane: Pane,
    d: &ContextDetail,
    status: Option<SessionStatus>,
    open: Signal<BTreeSet<String>>,
    all: Signal<BTreeSet<String>>,
) -> Element {
    let every = total(&d.every_request);
    let convo = total(&d.conversation);
    let mut c = column(2.0)
        .child(header(app, pane, d, status, every, convo))
        .child(section("Sent with every request", &present::tokens(every)));
    for cat in &d.every_request {
        c = c.child(category(cat, Some(d.used), open, all));
    }
    c = c.child(section("Conversation", &present::tokens(convo)));
    for cat in &d.conversation {
        c = c.child(category(cat, Some(d.used), open, all));
    }
    if !d.not_loaded.is_empty() {
        c = c.child(section("Not loaded", ""));
        for cat in &d.not_loaded {
            c = c.child(category(cat, None, open, all));
        }
    }
    c.into_element()
}

fn total(cats: &[ContextCategory]) -> u64 {
    cats.iter().map(|c| c.tokens).sum()
}

/// `part` of `whole` in percent; 0 of nothing.
#[allow(clippy::cast_precision_loss)] // display only
fn share(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 * 100.0 / whole as f64) as f32
    }
}

/// The session's state and model, how much of the window is used, then the bar and its legend.
fn header(
    app: &App,
    pane: Pane,
    d: &ContextDetail,
    status: Option<SessionStatus>,
    every: u64,
    convo: u64,
) -> Element {
    let t = theme();
    let free = d
        .window
        .saturating_sub(d.used)
        .saturating_sub(d.autocompact_buffer);
    let seg = |c: u32, part: u64| {
        div()
            .width(pct(share(part, d.window)))
            .height(pct(100.0))
            .background(Color::hex(c))
            .into_element()
    };
    let legend = |c: u32, name: &str, tok: u64| {
        row(5.0)
            .child(
                div()
                    .width(8.0)
                    .height(8.0)
                    .radius(2.0)
                    .background(Color::hex(c)),
            )
            .child(
                text(name.to_owned())
                    .text_size(11.0)
                    .text_color(t.muted_foreground),
            )
            .child(text(present::tokens(tok)).text_size(11.0))
            .into_element()
    };
    let state = status.map_or("Unknown", |st| match st {
        SessionStatus::Running => "Working",
        SessionStatus::Idle => "Idle",
        SessionStatus::WaitingForUser => "Waiting",
        SessionStatus::Stopped => "Stopped",
    });
    column(8.0)
        .child(
            row(8.0)
                .child(
                    div()
                        .padding_x(6.0)
                        .padding_y(1.0)
                        .radius(6.0)
                        .background(t.muted)
                        .child(text(state).text_size(11.0).text_color(t.muted_foreground)),
                )
                .child(
                    text(d.model.clone().unwrap_or_default())
                        .text_size(12.0)
                        .font_family(gui::FontFamily::GEIST_MONO)
                        .truncate(true)
                        .min_width(0.0)
                        .flex_grow(1.0),
                )
                .child(
                    text(format!(
                        "{} of {} · {:.0}%",
                        present::tokens(d.used),
                        present::tokens(d.window),
                        share(d.used, d.window)
                    ))
                    .text_size(11.0)
                    .text_color(t.muted_foreground)
                    .nowrap(true),
                )
                .child(refresh(app, pane)),
        )
        .child(
            row(0.0)
                .height(8.0)
                .radius(4.0)
                .overflow(Overflow::Hidden)
                .background(t.border)
                .child(seg(EVERY_REQUEST, every))
                .child(seg(CONVERSATION, convo))
                .child(seg(AUTOCOMPACT, d.autocompact_buffer)),
        )
        .child(
            row(12.0)
                .flex_wrap(true)
                .child(legend(EVERY_REQUEST, "Every request", every))
                .child(legend(CONVERSATION, "Conversation", convo))
                .when(d.autocompact_buffer > 0, |r| {
                    r.child(legend(AUTOCOMPACT, "Autocompact", d.autocompact_buffer))
                })
                .child(legend(FREE, "Free", free)),
        )
        .into_element()
}

/// A section's title and its tokens.
fn section(title: &str, tok: &str) -> Element {
    let t = theme();
    row(8.0)
        .padding_top(12.0)
        .padding_bottom(4.0)
        .child(
            text(title.to_owned())
                .text_size(11.0)
                .font_weight(500)
                .text_color(t.muted_foreground)
                .flex_grow(1.0),
        )
        .child(
            text(tok.to_owned())
                .text_size(11.0)
                .text_color(t.muted_foreground),
        )
        .into_element()
}

/// A category's row, and its items while it is open. `used`: the share's whole; `None` for a category that is
/// not in the window, which shows no share.
fn category(
    cat: &ContextCategory,
    used: Option<u64>,
    open: Signal<BTreeSet<String>>,
    all: Signal<BTreeSet<String>>,
) -> Element {
    let cat = cat.clone();
    let id = cat.id.clone();
    dynamic_view(
        move || {
            (
                open.with(|o| o.contains(&id)),
                all.with(|a| a.contains(&id)),
            )
        },
        move |(is_open, show_all): &(bool, bool)| {
            let mut c = column(0.0).child(category_row(&cat, used, *is_open, open));
            if *is_open {
                let shown = if *show_all {
                    cat.items.len()
                } else {
                    FIRST_ITEMS
                };
                for item in cat.items.iter().take(shown) {
                    c = c.child(leaf(item));
                }
                let more = cat.items.len().saturating_sub(shown);
                if more > 0 {
                    let id = cat.id.clone();
                    c = c.child(
                        row(0.0)
                            .named("context-more")
                            .padding_left(28.0)
                            .padding_y(3.0)
                            .cursor(Cursor::Pointer)
                            .on_click(move |_| {
                                all.update(|a| {
                                    a.insert(id.clone());
                                });
                            })
                            .child(
                                text(format!("{more} more"))
                                    .text_size(11.0)
                                    .text_color(theme().muted_foreground),
                            ),
                    );
                }
            }
            c.into_element()
        },
    )
    .into_element()
}

/// Fold chevron (when it lists items), name, a small bar of its share, the share, its tokens.
fn category_row(
    cat: &ContextCategory,
    used: Option<u64>,
    is_open: bool,
    open: Signal<BTreeSet<String>>,
) -> Element {
    let t = theme();
    let foldable = !cat.items.is_empty();
    let id = cat.id.clone();
    let chevron = if foldable {
        icon(if is_open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        })
        .size(12.0)
        .text_color(t.muted_foreground)
        .into_element()
    } else {
        div().width(12.0).flex_shrink(0.0).into_element()
    };
    let (bar, pc) = match used {
        Some(used) => {
            let p = share(cat.tokens, used);
            (
                div()
                    .width(56.0)
                    .height(3.0)
                    .radius(2.0)
                    .flex_shrink(0.0)
                    .background(t.border)
                    .child(
                        div()
                            .width(pct(p.clamp(2.0, 100.0)))
                            .height(pct(100.0))
                            .radius(2.0)
                            .background(t.muted_foreground),
                    )
                    .into_element(),
                if p < 1.0 {
                    "<1%".to_owned()
                } else {
                    format!("{p:.0}%")
                },
            )
        }
        None => (
            div().width(56.0).flex_shrink(0.0).into_element(),
            String::new(),
        ),
    };
    row(8.0)
        .named("context-category")
        .height(28.0)
        .padding_x(8.0)
        .radius(6.0)
        .background(if is_open { t.muted } else { Color::TRANSPARENT })
        .when(foldable, |r| {
            r.cursor(Cursor::Pointer).on_click(move |_| {
                open.update(|o| {
                    if !o.remove(&id) {
                        o.insert(id.clone());
                    }
                });
            })
        })
        .child(chevron)
        .child(
            text(cat.name.clone())
                .text_size(12.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .truncate(true),
        )
        .child(bar)
        .child(
            text(pc)
                .text_size(11.0)
                .text_color(t.muted_foreground)
                .width(32.0)
                .flex_shrink(0.0)
                .text_align(TextAlign::Right),
        )
        .child(
            text(present::tokens(cat.tokens))
                .text_size(12.0)
                .width(44.0)
                .flex_shrink(0.0)
                .text_align(TextAlign::Right),
        )
        .into_element()
}

/// An item of an open category: its name, a muted line on where it comes from, its tokens.
fn leaf(item: &ContextItem) -> Element {
    let t = theme();
    row(8.0)
        .padding_left(28.0)
        .padding_right(8.0)
        .padding_y(3.0)
        .child(
            column(1.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .child(text(item.name.clone()).text_size(12.0).truncate(true))
                .when(!item.detail.is_empty(), |c| {
                    c.child(
                        text(item.detail.clone())
                            .text_size(11.0)
                            .font_family(gui::FontFamily::GEIST_MONO)
                            .text_color(t.muted_foreground)
                            .truncate(true),
                    )
                }),
        )
        .child(
            text(present::tokens(item.tokens))
                .text_size(12.0)
                .text_color(t.muted_foreground)
                .flex_shrink(0.0),
        )
        .into_element()
}
