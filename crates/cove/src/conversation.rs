//! The main area: the start page when no session is open, else the open session: its header, its transcript
//! in a centred column, and the composer under it.
use std::cell::Cell;
use std::rc::Rc;

use chatcn::composer::{PromptEditor, PromptInputProps, PromptSubmit, SendStatus, prompt_input, prompt_input_submit};
use cove_proto::{Request, SessionStatus};
use gui::component::{dynamic_view, each, show};
use gui::events::{Key, KeyEvent};
use gui::prelude::*;
use gui::{Color, Div, Element, Icon, ScrollHandle, Signal, div, icon, text, text_bound};
use shadcn::{ButtonSize, ButtonVariant, Toast, ToastKind, SelectSize, button, select, theme, toast, tooltip};

use crate::app::{
    AMBER, App, BLUE, HostView, State, Undelivered, column, default_host, dot, fail, find_session, load_older, new_project,
    new_session, now_unix, open_mode, row, send, send_open, set_open_mode, status_color,
};
use crate::attach_images::{self, Attached};
use crate::items::{Cx, Shown, item_view, picture};
use crate::net::Cmd;
use crate::present;

/// Widest the transcript and the composer grow.
const COLUMN: f32 = 760.0;

/// A column `COLUMN` wide at most, centred in the width it has.
fn centred(inner: Div) -> Div {
    row(0.0).justify_content(Justify::Center).align_items(Align::Start).width(pct(100.0)).child(inner.width(pct(100.0)).max_width(COLUMN))
}

// ── start page ───────────────────────────────────────────────────────────────

/// No session open: the projects to start one in, most recently used first, and New project.
pub(crate) fn home(app: App) -> Element {
    let s = app.s;
    let a = app.clone();
    div()
        .size(pct(100.0))
        .display(Display::Flex)
        .justify_content(Justify::Center)
        .overflow_y(Overflow::Scroll)
        .child(
            column(20.0)
                .width(pct(100.0))
                .max_width(560.0)
                .padding_x(24.0)
                .padding_top(120.0)
                .padding_bottom(40.0)
                .child(
                    column(6.0)
                        .child(text("Start a session").text_size(26.0).font_weight(600))
                        .child(text("Pick a project: a new Claude Code session starts in its folder.").text_color(theme().muted_foreground)),
                )
                .child(dynamic_view(move || s.hosts.get(), move |hosts| recent_projects(&a, hosts)))
                .child(
                    row(0.0).child(
                        button(ButtonVariant::Outline, ButtonSize::Default)
                            .icon_start(icon(Icon::Plus).size(16.0))
                            .child("New project")
                            .on_click(move |_| new_project(&app, &default_host(s))),
                    ),
                ),
        )
        .into_element()
}

/// The projects of connected hosts, the one with the newest session first.
fn recent_projects(app: &App, hosts: &[HostView]) -> Element {
    let t = theme();
    let mut all: Vec<_> = hosts
        .iter()
        .filter(|h| h.up)
        .flat_map(|h| h.projects.iter().map(move |p| (h.name.clone(), p)))
        .map(|(h, p)| {
            let newest = p.sessions.iter().filter_map(|x| present::unix_seconds(&x.created_at)).max().unwrap_or(i64::MIN);
            (newest, h, p.project.clone(), p.sessions.len())
        })
        .collect();
    all.sort_by_key(|a| std::cmp::Reverse(a.0));
    if all.is_empty() {
        let connected = hosts.iter().any(|h| h.up);
        return column(4.0)
            .padding(20.0)
            .radius(12.0)
            .border(1.0)
            .border_color(t.border)
            .child(text(if connected { "No projects yet" } else { "Connecting to your hosts…" }).font_weight(500))
            .child(
                text(if connected { "Create a project to point cove at a folder on a host." } else { "Projects show here once a host answers." })
                    .text_size(13.0)
                    .text_color(t.muted_foreground),
            )
            .into_element();
    }
    let now = now_unix();
    let mut list = column(0.0).radius(12.0).border(1.0).border_color(t.border).overflow(Overflow::Hidden);
    for (i, (newest, host, p, count)) in all.into_iter().take(8).enumerate() {
        let a = app.clone();
        let (h, id) = (host.clone(), p.id.clone());
        let hovered = Signal::new(false);
        let when = if newest == i64::MIN {
            "no sessions".to_owned()
        } else {
            format!("{count} session{} · {}", if count == 1 { "" } else { "s" }, present::ago_secs(now.saturating_sub(newest)))
        };
        list = list.child(
            row(12.0)
                .padding_x(16.0)
                .padding_y(12.0)
                .cursor(Cursor::Pointer)
                .when(i > 0, |r| r.border_top(1.0).border_color(t.border))
                .background({
                    let hover = theme().muted.opacity(0.6);
                    move || hovered.get().then_some(hover)
                })
                .on_hover(move |on| hovered.set(on))
                .on_click(move |_| new_session(&a, h.clone(), id.clone()))
                .child(
                    div()
                        .padding(8.0)
                        .radius(8.0)
                        .background(t.muted)
                        .child(icon(Icon::Folder).size(16.0).text_color(t.muted_foreground)),
                )
                .child(
                    column(2.0)
                        .flex_grow(1.0)
                        .min_width(0.0)
                        .child(text(p.name.clone()).font_weight(500).truncate(true))
                        .child(text(format!("{} · {}", present::host_label(&host), p.path)).text_size(12.0).text_color(t.muted_foreground).truncate(true)),
                )
                .child(text(when).text_size(12.0).text_color(t.muted_foreground).flex_shrink(0.0))
                .child(
                    icon(Icon::ArrowRight)
                        .size(16.0)
                        .text_color(t.muted_foreground)
                        .opacity(move || if hovered.get() { 1.0 } else { 0.0 }),
                ),
        );
    }
    list.into_element()
}

// ── the open session ─────────────────────────────────────────────────────────

/// The open session (`State::open`): mounted once while a session is open; its parts follow `open`.
pub(crate) fn conversation(app: App) -> Element {
    let t = theme();
    let s = app.s;
    let cx = Cx { app: app.clone(), expanded: s.expanded };
    let scroll = ScrollHandle::new();
    // Offset and range at the last layout: follow new output while the reader is at the bottom, and load
    // earlier turns when they scroll up to the top.
    let last = Rc::new(Cell::new((0.0_f32, 0.0_f32)));
    let hook = app.clone();
    scroll.on_layout(move |l| {
        let (prev_off, prev_max) = last.get();
        let (off, max) = (l.offset.1, l.max.1);
        last.set((off, max));
        if hook.jump.replace(false) {
            scroll.scroll_to((0.0, max));
            last.set((max, max));
            return true;
        }
        if max > prev_max + 0.5 && prev_off >= prev_max - 8.0 && off < max - 0.5 {
            scroll.scroll_to((0.0, max));
            last.set((max, max));
            return true;
        }
        if off <= 0.0 && prev_off > 0.0 {
            load_older(&hook);
        }
        false
    });
    let more = app.clone();
    let items_cx = cx;
    column(0.0)
        .size(pct(100.0))
        .background(t.background)
        .child(header(&app))
        .child(
            div().flex_grow(1.0).min_height(0.0).overflow_y(Overflow::Scroll).track_scroll(&scroll).child(centred(
                column(0.0)
                    .padding_x(28.0)
                    .padding_top(24.0)
                    .padding_bottom(24.0)
                    .child(show(
                        move || !s.older_done.get() && s.transcript.with(|t| t.first_seq().is_some_and(|f| f > 1)),
                        move || {
                            let a = more.clone();
                            row(8.0).justify_content(Justify::Center).child(
                                button(ButtonVariant::Ghost, ButtonSize::Sm)
                                    .child(text_bound(move || {
                                        if s.loading_older.get() { "Loading…" } else { "Load earlier messages" }.to_owned()
                                    }))
                                    .on_click(move |_| load_older(&a)),
                            )
                        },
                    ))
                    .child(show(
                        move || s.loaded.get() && s.transcript.with(|t| t.items().is_empty()),
                        move || {
                            column(6.0)
                                .align_items(Align::Center)
                                .padding_top(80.0)
                                .child(icon(Icon::MessageCircleDashed).size(28.0).text_color(theme().muted_foreground))
                                .child(text("No messages yet").font_weight(500))
                                .child(text("Ask Claude something below.").text_size(13.0).text_color(theme().muted_foreground))
                        },
                    ))
                    .child(each(
                        move || s.transcript.with(|t| t.items().iter().cloned().map(Shown).enumerate().collect()),
                        |(i, _): &(usize, Shown)| *i,
                        move |r| {
                            let cx = items_cx.clone();
                            let key = r.key();
                            dynamic_view(move || r.item().1, move |shown: &Shown| item_view(&cx, &format!("{key}"), &shown.0))
                        },
                    )),
            )),
        )
        .child(centred(column(8.0).padding_x(28.0).padding_bottom(18.0).child(composer(app.clone()))))
        .into_element()
}

/// The open session's status: the transcript's, else the session list's. Tracks both.
fn status_of(s: State) -> Option<SessionStatus> {
    s.transcript.with(|t| t.header().status).or_else(|| open_session_info(s).map(|(x, _)| x.status))
}

/// The open session's entry in the host lists, and its project. Tracks both.
fn open_session_info(s: State) -> Option<(cove_proto::SessionInfo, cove_proto::Project)> {
    let (host, id) = s.open.get()?;
    s.hosts.with(|hs| find_session(hs, &host, &id))
}

/// A seat belongs to a specific CLI process. Never infer it from the pool's current load.
fn account_caption(s: State) -> String {
    let account = s.transcript.with(|t| t.header().account.clone());
    let active = matches!(status_of(s), Some(SessionStatus::Running | SessionStatus::WaitingForUser));
    let prefix = if active { "Account" } else { "Last account" };
    let label = match account {
        Some(cove_proto::SessionAccount::HostLogin) => "Host login".to_owned(),
        Some(cove_proto::SessionAccount::Seat(id)) => {
            let host = s.open.with(|o| o.as_ref().map(|(h, _)| h.clone()));
            s.hosts.with(|hosts| hosts.iter().find(|h| Some(&h.name) == host.as_ref())
                .map_or_else(|| id.clone(), |h| crate::account_pool::display_name(&h.accounts, &id)))
        }
        None => return "Account · Not recorded".to_owned(),
    };
    format!("{prefix} · {label}")
}

fn header(app: &App) -> Div {
    let t = theme();
    let s = app.s;
    let stop_app = app.clone();
    column(4.0)
        .padding_x(20.0)
        .padding_bottom(8.0)
        .border_bottom(1.0)
        .border_color(t.border)
        .child(
            // One line: the title, then where it runs, muted; the path gives way first. It shares the window's
            // top strip, on the line of its buttons.
            row(10.0)
                .min_height(crate::app::title_row_height)
                .child(
                    row(10.0)
                        .flex_grow(1.0)
                        .min_width(0.0)
                        .child(
                            text_bound(move || {
                                open_session_info(s)
                                    .map(|(x, _)| x.title)
                                    .filter(|t| !t.is_empty())
                                    .unwrap_or_else(|| "New session".to_owned())
                            })
                            .font_weight(600)
                            .text_size(13.0)
                            .flex_shrink(0.0)
                            .max_width(pct(60.0))
                            .truncate(true),
                        )
                        .child(
                            text_bound(move || {
                                let path = open_session_info(s).map(|(_, p)| p.path).unwrap_or_default();
                                let host = s.open.with(|o| o.as_ref().map(|(h, _)| present::host_label(h).to_owned())).unwrap_or_default();
                                format!("{host} · {path}")
                            })
                            .text_size(12.0)
                            .text_color(t.muted_foreground)
                            .truncate(true),
                        ),
                )
                .child(div().flex_shrink(0.0).max_width(pct(40.0)).child(tooltip(
                    div().min_width(0.0).child(
                        text_bound(move || account_caption(s)).text_size(12.0).text_color(t.muted_foreground).truncate(true),
                    ),
                    text_bound(move || account_caption(s)),
                )))
                // Only a session doing something, or waiting for the user, gets a badge: idle is the normal state.
                .child(dynamic_view(move || status_of(s), |st: &Option<SessionStatus>| match st {
                    Some(st @ (SessionStatus::Running | SessionStatus::WaitingForUser)) => status_badge(*st).into_element(),
                    _ => Element::Empty,
                }))
                .child(show(
                    move || status_of(s) == Some(SessionStatus::Running),
                    move || {
                        let a = stop_app.clone();
                        button(ButtonVariant::Outline, ButtonSize::Sm)
                            .icon_start(icon(Icon::Square).size(12.0))
                            .child("Stop")
                            .on_click(move |_| send_open(&a, |session| Request::Interrupt { session }))
                    },
                )),
        )
        .child(show(
            move || s.transcript.with(|t| !t.header().running_tasks.is_empty()),
            move || {
                text_bound(move || {
                    s.transcript.with(|t| {
                        let tasks = &t.header().running_tasks;
                        let names: Vec<&str> = tasks.iter().map(|x| x.description.as_str()).collect();
                        format!("{} background task{} running: {}", tasks.len(), if tasks.len() == 1 { "" } else { "s" }, names.join(", "))
                    })
                })
                .text_size(12.0)
                .text_color(Color::hex(BLUE))
            },
        ))
        .child(show(
            move || s.transcript.with(|t| t.header().rate_limit_until.is_some()),
            move || {
                text_bound(move || {
                    s.transcript.with(|t| format!("Rate limited until {}", t.header().rate_limit_until.clone().unwrap_or_default()))
                })
                .text_size(12.0)
                .text_color(Color::hex(AMBER))
            },
        ))
        .child(show(
            move || s.transcript.with(|t| t.header().last_error.is_some()),
            move || {
                text_bound(move || {
                    let h = s.open.with(|o| o.as_ref().map(|(h, _)| h.clone())).unwrap_or_default();
                    s.transcript.with(|t| match &t.header().last_error {
                        Some((kind, msg)) => match present::error_action(*kind, &h) {
                            Some(action) => action,
                            None => present::cut(msg, 160),
                        },
                        None => String::new(),
                    })
                })
                .text_size(12.0)
                .text_color(theme().destructive)
            },
        ))
}

/// A pill with the status's dot and word.
fn status_badge(st: SessionStatus) -> Div {
    let c = status_color(st);
    row(6.0)
        .padding_x(10.0)
        .padding_y(3.0)
        .radius(999.0)
        .background(c.opacity(0.1))
        .child(dot(c, 6.0))
        .child(text(present::status_word(st)).text_size(12.0).font_weight(500).text_color(c))
}

// ── composer ─────────────────────────────────────────────────────────────────

/// ⌘V.
fn is_paste(e: &KeyEvent) -> bool {
    e.modifiers.command && !e.modifiers.shift && matches!(&e.key, Key::Character(c) if c.eq_ignore_ascii_case("v"))
}

/// Attaches the clipboard's image, if it holds one; `true` when it did (the paste is then taken).
fn paste_image(app: &App) -> bool {
    match attach_images::clipboard_png() {
        Ok(Some(png)) => {
            add_image(app.s, &app.next_image, &png);
            true
        }
        Ok(None) => false,
        Err(e) => {
            fail(e);
            false
        }
    }
}

/// Adds image `bytes` to the composer, or says why not.
pub(crate) fn add_image(s: State, next: &Cell<u64>, bytes: &[u8]) {
    let id = next.get();
    next.set(id.wrapping_add(1));
    match attach_images::attach(bytes, s.attached.with_untracked(Vec::len), id) {
        Ok(a) => s.attached.update(|v| v.push(a)),
        Err(e) => {
            toast(Toast::new(ToastKind::Warning, "Image not attached").description(e));
        }
    }
}

/// Opens the file chooser on its own thread; what it reads comes back through `app.picked`.
fn pick_images(app: &App) {
    let picked = app.picked.clone();
    let spawned = std::thread::Builder::new().name("image-picker".to_owned()).spawn(move || {
        // The window closed: nothing to attach to.
        let _ = picked.send(attach_images::pick_files());
    });
    if let Err(e) = spawned {
        fail(format!("Could not open the file chooser: {e}"));
    }
}

/// The composer's images, each with a remove button.
fn attachment_tray(s: State) -> Element {
    row(8.0)
        .flex_wrap(true)
        .child(each(
            move || s.attached.get(),
            |a: &Attached| a.id,
            move |r| {
                dynamic_view(move || r.item(), move |a: &Attached| {
                    let id = a.id;
                    row(2.0)
                        .align_items(Align::Start)
                        .child(picture(&a.thumb, 64.0))
                        .child(button(ButtonVariant::Ghost, ButtonSize::IconXs).child(icon(Icon::CircleX).size(14.0)).on_click(move |_| {
                            s.attached.update(|v| v.retain(|x| x.id != id));
                        }))
                })
            },
        ))
        .into_element()
}

fn composer(app: App) -> Element {
    let s = app.s;
    let stop = app.clone();
    let paste = app.clone();
    let retry = app.clone();
    let attach = app.clone();
    column(8.0)
        .child(show(
            move || s.undelivered.with(|u| u.as_ref().is_some_and(|u| s.open.with(|o| o.as_ref() == Some(&(u.host.clone(), u.session.clone()))))),
            move || undelivered_banner(&retry),
        ))
        .child(
            prompt_input(
                PromptInputProps::default()
                    // Prompts sent during a running turn queue on the host, so the composer always sends; Stop is
                    // in the header.
                    .status(SendStatus::Idle)
                    .placeholder("Message Claude…".to_owned())
                    .has_content(move || !s.attached.with(Vec::is_empty))
                    .on_submit(move |p: PromptSubmit| {
                        let text = p.text.trim().to_owned();
                        let images: Vec<_> = s.attached.get_untracked().into_iter().map(|a| a.input).collect();
                        if text.is_empty() && images.is_empty() {
                            return;
                        }
                        let Some((host, session)) = s.open.get_untracked() else { return };
                        send_prompt(&app, Undelivered { host, session, text, images, error: String::new() });
                        gui::batch(|| {
                            s.composer.set(String::new());
                            s.attached.set(Vec::new());
                        });
                    })
                    .on_stop(move || send_open(&stop, |session| Request::Interrupt { session })),
            )
            .model(s.composer)
            .attachments(move || !s.attached.with(Vec::is_empty), move || attachment_tray(s))
            .tools(move || {
                let a = attach.clone();
                let mode_app = attach.clone();
                // The composer sets a text cursor that its children inherit; its controls point.
                row(2.0)
                    .cursor(Cursor::Pointer)
                    .child(tooltip(
                        button(ButtonVariant::Ghost, ButtonSize::IconSm)
                            .named("attach-images")
                            .child(icon(Icon::Paperclip).size(16.0))
                            .on_click(move |_| pick_images(&a)),
                        text("Attach images (or paste one with ⌘V)"),
                    ))
                    .child(
                        select(
                            gui::Bind::value(move || Some(present::mode_value(open_mode(s)).to_owned())).on_change(
                                move |v: Option<String>| {
                                    if let Some(mode) = v.as_deref().and_then(present::mode_of) {
                                        set_open_mode(&mode_app, mode);
                                    }
                                },
                            ),
                            |cx| {
                                vec![
                                    cx.value("Permission mode"),
                                    cx.content(|c| present::MODES.iter().map(|(_, v, label)| c.item(*v, *label).finish()).collect())
                                        .min_width(200.0)
                                        .finish(),
                                ]
                            },
                        )
                        .size(SelectSize::Sm)
                        .border(0.0)
                        .background(None::<gui::Color>),
                    )
            })
            .actions(|| div().cursor(Cursor::Pointer).child(prompt_input_submit()))
            .editor(PromptEditor::default().keys(move |_, e| is_paste(e) && paste_image(&paste))),
        )
        .into_element()
}

/// Sends prompt `p` (its `error` unused). A host that is not connected would hold it until it is, with
/// nothing on screen, so it stays undelivered at once, offered for a retry.
fn send_prompt(app: &App, p: Undelivered) {
    let s = app.s;
    let up = s.hosts.with_untracked(|hs| hs.iter().any(|h| h.name == p.host && h.up));
    if up {
        s.undelivered.set(None);
        send(app, Cmd::Prompt { host: p.host, session: p.session, text: p.text, images: p.images });
    } else {
        let error = format!("{} is not connected", present::host_label(&p.host));
        s.undelivered.set(Some(Undelivered { error, ..p }));
    }
}

/// The prompt that did not reach its host: its text, why, and a retry that sends it again as it was.
fn undelivered_banner(app: &App) -> Div {
    let t = theme();
    let s = app.s;
    let a = app.clone();
    row(10.0)
        .padding_x(12.0)
        .padding_y(10.0)
        .radius(10.0)
        .border(1.0)
        .border_color(t.destructive.opacity(0.4))
        .background(t.destructive.opacity(0.05))
        .child(icon(Icon::TriangleAlert).size(16.0).text_color(t.destructive))
        .child(
            column(2.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .child(
                    text_bound(move || s.undelivered.with(|u| u.as_ref().map(|u| format!("Not delivered: {}", u.error)).unwrap_or_default()))
                        .text_size(13.0)
                        .font_weight(500)
                        .text_color(t.destructive),
                )
                .child(
                    text_bound(move || s.undelivered.with(|u| u.as_ref().map(|u| u.text.clone()).unwrap_or_default()))
                        .text_size(12.0)
                        .text_color(t.muted_foreground)
                        .truncate(true),
                ),
        )
        .child(button(ButtonVariant::Outline, ButtonSize::Xs).child("Retry").on_click(move |_| {
            if let Some(u) = s.undelivered.get_untracked() {
                send_prompt(&a, u);
            }
        }))
        .child(button(ButtonVariant::Ghost, ButtonSize::Xs).child("Dismiss").on_click(move |_| s.undelivered.set(None)))
}
