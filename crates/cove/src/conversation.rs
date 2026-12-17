//! The page beside the sidebar: a title row, then the start page when no session is open, else the session's chat.
use std::cell::Cell;
use std::rc::Rc;

use cove_proto::{Request, SessionStatus};
use gui::component::{dynamic_view, each, show};
use gui::prelude::*;
use gui::{
    Callback, Computed, Div, Element, Icon, Key, KeyEvent, Signal, div, icon, text, text_bound,
};
use shadcn::{ButtonSize, ButtonVariant, Toast, ToastKind, button, spinner, theme, toast};

use crate::agent_pane::is_forward;
use crate::app::{
    App, HostView, Pane, Sending, State, Undelivered, column, default_host, fail, find_session,
    load_older, new_child, new_project, new_session, now_unix, open_mode, row, send, send_open,
    set_open_mode, status_color, title_row_height,
};
use crate::attach_files;
use crate::attach_images::{self, Attached};
use crate::chat::{self, ChatActions, ChatProps, Side, Slot};
use crate::chat_parts::{self, Role, Turn};
use crate::items::{Cx, picture};
use crate::model_settings::model_settings;
use crate::net::Cmd;
use crate::present;
use crate::queue::edit_queue;
use crate::self_improve;
use crate::side_tabs::{SideTab, rail, side_panel};
use crate::view::Item;

// ── the page ─────────────────────────────────────────────────────────────────

/// The start page under its title row, or the open session's chat with its title row and side panel; the side
/// bar's icons on the window's edge while a session is open.
pub(crate) fn page(app: App) -> Element {
    let (s, pane) = (app.s, app.s.pane);
    let key_app = app.clone();
    row(0.0)
        .named("page")
        .position(Position::Relative)
        .on_key_down(move |e: &KeyEvent| {
            // ⌘; starts a side chat of the open session from its latest point.
            let side_chat =
                e.modifiers.primary() && matches!(&e.key, Key::Character(c) if c == ";");
            if side_chat && pane.open.with_untracked(Option::is_some) {
                new_child(&key_app, pane, cove_proto::ChildKind::SideChat, None);
            }
            side_chat
        })
        .size(pct(100.0))
        .align_items(Align::Stretch)
        .child(
            div()
                .flex_grow(1.0)
                .min_width(0.0)
                .height(pct(100.0))
                .child(dynamic_view(move || pane.open.with(Option::is_some), {
                    let app = app.clone();
                    move |open| {
                        if *open {
                            conversation(app.clone(), pane)
                        } else {
                            column(0.0)
                                .size(pct(100.0))
                                .child(title_row(app.s, pane))
                                .child(
                                    div()
                                        .flex_grow(1.0)
                                        .min_height(0.0)
                                        .child(home(app.clone())),
                                )
                                .into_element()
                        }
                    }
                })),
        )
        .child(show(move || pane.open.with(Option::is_some), {
            let app = app.clone();
            move || rail(app.clone(), pane)
        }))
        .child(show(
            move || {
                pane.open.with(|o| {
                    o.as_ref()
                        .is_some_and(|k| s.archiving.with(|a| a.contains(k)))
                })
            },
            archiving_seal,
        ))
        .into_element()
}

/// Covers the open session while its host archives it: the chat stays visible underneath and takes no input.
fn archiving_seal() -> Div {
    let t = theme();
    div()
        .named("archiving-page")
        .position(Position::Absolute)
        .inset(0.0)
        .display(Display::Flex)
        .align_items(Align::Center)
        .justify_content(Justify::Center)
        .background(t.background.opacity(0.7))
        .on_click(|_| {})
        .child(
            column(6.0)
                .align_items(Align::Center)
                .padding(20.0)
                .min_width(260.0)
                .radius(12.0)
                .border(1.0)
                .border_color(t.border)
                .background(t.card)
                .child(
                    row(8.0)
                        .child(spinner().size(16.0).text_color(t.foreground))
                        .child(text("Archiving session").text_size(14.0)),
                )
                .child(
                    text("Stopping Claude Code…")
                        .text_size(12.0)
                        .text_color(t.muted_foreground),
                ),
        )
}

/// The open session's status and title, on the window buttons' line, over the thread; the side panel's top row
/// continues it. A press on it moves the window, like the sidebar's top row. Empty while no session is open.
fn title_row(s: State, pane: Pane) -> Div {
    let t = theme();
    let title = move || match open_session_info(s, pane) {
        Some((x, p)) if x.title.is_empty() => format!("New session · {}", p.name),
        Some((x, p)) => format!("{} · {}", x.title, p.name),
        None => "Session".to_owned(),
    };
    let status = move || status_of(s, pane).map_or(theme().muted_foreground, status_color);
    row(8.0)
        .named("page-title")
        .window_drag(true)
        .height(title_row_height)
        .flex_shrink(0.0)
        .padding_x(16.0)
        .border_bottom(1.0)
        .border_color(t.border)
        // A narrow screen shows the list or the session: this goes back to the list.
        .child(show(crate::app::narrow, move || {
            button(ButtonVariant::Ghost, ButtonSize::IconSm)
                .named("back")
                .aria_label("Sessions")
                .margin_left(-8.0)
                .child(icon(Icon::ChevronLeft).size(18.0))
                .on_click(move |_| s.list_open.set(true))
        }))
        .child(show(
            move || pane.open.with(Option::is_some),
            move || {
                row(8.0)
                    .min_width(0.0)
                    .child(
                        div()
                            .background(status)
                            .width(7.0)
                            .height(7.0)
                            .radius(3.5)
                            .flex_shrink(0.0),
                    )
                    .child(
                        text_bound(title)
                            .text_size(13.0)
                            .font_weight(600)
                            .truncate(true)
                            .min_width(0.0),
                    )
            },
        ))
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
                        .child(
                            text("Pick a project: a new Claude Code session starts in its folder.")
                                .text_color(theme().muted_foreground),
                        ),
                )
                .child(dynamic_view(
                    move || s.hosts.get(),
                    move |hosts| recent_projects(&a, hosts),
                ))
                .child(
                    row(0.0).child(
                        button(ButtonVariant::Outline, ButtonSize::Default)
                            .icon_start(icon(Icon::Plus).size(16.0))
                            .child("New project")
                            .on_click(move |_| {
                                if let Some(host) = default_host(s) {
                                    new_project(&app, &host);
                                }
                            }),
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
            let newest = p
                .sessions
                .iter()
                .filter_map(|x| present::unix_seconds(&x.created_at))
                .max()
                .unwrap_or(i64::MIN);
            let count = p.sessions.iter().filter(|x| x.parent.is_none()).count();
            (newest, h, p.project.clone(), count)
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
            .child(
                text(if connected {
                    "No projects yet"
                } else {
                    "Connecting to your hosts…"
                })
                .font_weight(500),
            )
            .child(
                text(if connected {
                    "Create a project to point cove at a folder on a host."
                } else {
                    "Projects show here once a host answers."
                })
                .text_size(13.0)
                .text_color(t.muted_foreground),
            )
            .into_element();
    }
    let now = now_unix();
    let mut list = column(0.0)
        .radius(12.0)
        .border(1.0)
        .border_color(t.border)
        .overflow(Overflow::Hidden);
    for (i, (newest, host, p, count)) in all.into_iter().take(8).enumerate() {
        let a = app.clone();
        let (h, id) = (host.clone(), p.id.clone());
        let hovered = Signal::new(false);
        let when = if newest == i64::MIN {
            "no sessions".to_owned()
        } else {
            format!(
                "{count} session{} · {}",
                if count == 1 { "" } else { "s" },
                present::ago_secs(now.saturating_sub(newest))
            )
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
                        .child(
                            text(format!(
                                "{} · {}",
                                crate::app::host_label(app.s, &host),
                                p.path
                            ))
                            .text_size(12.0)
                            .text_color(t.muted_foreground)
                            .truncate(true),
                        ),
                )
                .child(
                    // Gives way before the name does: its shrink weight dwarfs the name column's, so a narrow
                    // pane truncates it to nothing before the name loses a letter.
                    text(when)
                        .text_size(12.0)
                        .text_color(t.muted_foreground)
                        .flex_shrink(1000.0)
                        .min_width(0.0)
                        .truncate(true),
                )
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

/// `pane`'s session as a chat: the thread, the composer with the host's queue, and the session's tabs (details,
/// context, background tasks, its agents) in the side panel.
pub(crate) fn conversation(app: App, pane: Pane) -> Element {
    chat::chat(chat_props(app, pane))
}

/// What `pane`'s session's chat shows and does, with its title row and side panel.
pub(crate) fn chat_props(app: App, pane: Pane) -> ChatProps {
    let st = app.s;
    let running = move || status_of(st, pane) == Some(SessionStatus::Running);
    let turns = move || {
        pane.transcript.with(|t| {
            let shown: Vec<Item> = t
                .items()
                .iter()
                .filter(|i| !matches!(i, Item::User { text, .. } if is_forward(text)))
                .cloned()
                .collect();
            chat_parts::turns(&shown, running())
        })
    };
    let (send_app, retry_app, queue_app, stop_app, mode_app, pick_app, paste_app) = (
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
    );
    let (side_app, older_app, banner_app, settings_app, fork_app) = (
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
    );
    let send = move |text: String| {
        let text = text.trim().to_owned();
        let images: Vec<_> = pane
            .attached
            .get_untracked()
            .into_iter()
            .map(|a| a.input)
            .collect();
        let files = pane.attached_files.get_untracked();
        let Some((host, session)) = pane.open.get_untracked() else {
            return false;
        };
        let what = self_improve::command(&text);
        let report = what.map(self_improve::prompt);
        let reporting = report.is_some();
        if what == Some("") {
            toast(
                Toast::new(ToastKind::Warning, "Nothing sent")
                    .description("Say what went wrong after /self-improve"),
            );
            return false;
        }
        if text.is_empty() && images.is_empty() && files.is_empty() {
            return false;
        }
        if (reporting || !files.is_empty()) && !pane.live.with_untracked(|l| l.can_attach_files) {
            toast(
                Toast::new(ToastKind::Warning, "Files not sent")
                    .description("This host is too old for file attachments. Update cove-host."),
            );
            return false;
        }
        let p = Undelivered {
            host,
            session,
            text: report.unwrap_or(text),
            images,
            files: Vec::new(),
            error: String::new(),
        };
        if reporting {
            self_improve::start(&send_app, p, files);
        } else {
            let files = files
                .into_iter()
                .map(attach_files::AttachedFile::into_input)
                .collect();
            send_prompt(&send_app, Undelivered { files, ..p });
        }
        pane.attached.set(Vec::new());
        pane.attached_files.set(Vec::new());
        true
    };
    // Retry sends a text prompt again; a transcript image or file id is no upload, so a prompt with either is not
    // retried.
    let retry = move |answer: String| {
        let Some((host, session)) = pane.open.get_untracked() else {
            return;
        };
        let thread: Vec<Turn> = turns();
        let prompt = thread
            .windows(2)
            .find_map(|pair| match pair {
                [prompt, reply] if reply.key == answer && prompt.role == Role::User => Some(prompt),
                _ => None,
            })
            .filter(|p| !chat_parts::has_attachments(p));
        if let Some(prompt) = prompt {
            send_prompt(
                &retry_app,
                Undelivered {
                    host,
                    session,
                    text: chat_parts::turn_text(prompt),
                    images: Vec::new(),
                    files: Vec::new(),
                    error: String::new(),
                },
            );
        }
    };
    let actions = ChatActions {
        send: Rc::new(send),
        stop: Rc::new(move || send_open(&stop_app, pane, |session| Request::Interrupt { session })),
        retry: Some(Rc::new(retry)),
        fork: Some(Rc::new(move |at, kind| {
            new_child(&fork_app, pane, kind, Some(at))
        })),
    };
    let modes: Vec<(String, String)> = present::MODES
        .iter()
        .map(|(_, v, label)| ((*v).to_owned(), (*label).to_owned()))
        .collect();
    let side: Slot = Rc::new(move || side_panel(side_app.clone(), pane));
    let older: Slot = Rc::new(move || {
        let a = older_app.clone();
        show(
            move || {
                !pane.older_done.get()
                    && pane
                        .transcript
                        .with(|t| t.first_seq().is_some_and(|f| f > 1))
            },
            move || {
                let a = a.clone();
                row(8.0).justify_content(Justify::Center).child(
                    button(ButtonVariant::Ghost, ButtonSize::Sm)
                        .child(text_bound(move || {
                            if pane.loading_older.get() {
                                "Loading…"
                            } else {
                                "Load earlier messages"
                            }
                            .to_owned()
                        }))
                        .on_click(move |_| load_older(&a, pane)),
                )
            },
        )
        .into_element()
    });
    let banner: Slot = Rc::new(move || {
        let retry = banner_app.clone();
        show(
            move || {
                st.undelivered.with(|u| {
                    u.as_ref().is_some_and(|u| {
                        pane.open
                            .with(|o| o.as_ref() == Some(&(u.host.clone(), u.session.clone())))
                    })
                })
            },
            move || undelivered_banner(&retry),
        )
        .into_element()
    });
    let settings: Rc<dyn Fn(Computed<bool>) -> Element> =
        Rc::new(move |compact| model_settings(settings_app.clone(), pane, compact));
    let attachments: Slot = Rc::new(move || attachment_tray(pane));
    ChatProps {
        cx: Cx {
            app: app.clone(),
            pane,
            live: false,
        },
        turns: Rc::new(turns),
        busy: Rc::new(running),
        sending: Rc::new(move || {
            outgoing(st, pane, |text| {
                (!is_forward(text)).then(|| text.to_owned())
            })
        }),
        stopping: Rc::new(move || {
            pane.open.with(|o| {
                o.as_ref().is_some_and(|(_, open)| {
                    crate::app::waiting_for(
                        st,
                        |r| matches!(r, Request::Interrupt { session } if session == open),
                    )
                })
            })
        }),
        actions,
        draft: pane.composer,
        queue: Rc::new(move || {
            pane.live.with(|l| {
                l.queue
                    .iter()
                    .map(|q| (q.id.clone(), q.text.clone()))
                    .collect()
            })
        }),
        on_queue: Callback::new(move |next: Vec<(String, String)>| {
            edit_queue(&queue_app, pane, &next)
        }),
        can_steer: Rc::new(move || pane.live.with(|l| l.can_steer)),
        on_steer: {
            let app = app.clone();
            Callback::new(move |id: String| {
                send_open(&app, pane, |session| Request::SteerQueued { session, id });
            })
        },
        todos: Rc::new(move || {
            pane.transcript
                .with(|t| chat_parts::latest_todos(t.items()))
        }),
        modes,
        mode: Rc::new(move || present::mode_value(open_mode(st, pane)).to_owned()),
        on_mode: Callback::new(move |v: String| {
            if let Some(mode) = present::mode_of(&v) {
                set_open_mode(&mode_app, pane, mode);
            }
        }),
        on_pick_files: Some(Callback::new(move |()| pick_images(&pick_app))),
        on_paste: Rc::new(move || paste_image(&paste_app)),
        header: Rc::new(move || title_row(st, pane).into_element()),
        before_thread: older,
        banner,
        settings,
        attachments,
        has_attachments: Rc::new(move || {
            !pane.attached.with(Vec::is_empty) || !pane.attached_files.with(Vec::is_empty)
        }),
        focus_request: pane.focus_composer,
        side_panel: side,
        // An agent the user opened shows even in a narrow page, and so does any tab on a phone-wide screen, which
        // never has room beside the thread; elsewhere the other tabs wait for room.
        side: Rc::new(move || match crate::side_tabs::shown(pane) {
            Some(SideTab::Agent(_)) => Side::Always,
            Some(_) if crate::app::narrow() => Side::Always,
            Some(_) => Side::IfRoom,
            None => Side::Closed,
        }),
        placeholder: "Message Claude…".to_owned(),
        queue_placeholder: "Queue a message for after this turn…".to_owned(),
        empty_title: "No messages yet".to_owned(),
        empty_description: "Ask Claude something below.".to_owned(),
    }
}

/// `pane`'s session's status: the transcript's, else the session list's. Tracks both.
pub(crate) fn status_of(s: State, pane: Pane) -> Option<SessionStatus> {
    pane.transcript
        .with(|t| t.header().status)
        .or_else(|| open_session_info(s, pane).map(|(x, _)| x.status))
}

/// `pane`'s session's entry in the host lists, and its project. Tracks both.
pub(crate) fn open_session_info(
    s: State,
    pane: Pane,
) -> Option<(cove_proto::SessionInfo, cove_proto::Project)> {
    let (host, id) = pane.open.get()?;
    s.hosts.with(|hs| find_session(hs, &host, &id))
}

// ── composer ─────────────────────────────────────────────────────────────────

/// Adds image `bytes` to the composer, or says why not.
pub(crate) fn add_image(s: Pane, next: &Cell<u64>, bytes: &[u8]) {
    let id = next.get();
    next.set(id.wrapping_add(1));
    match attach_images::attach(bytes, s.attached.with_untracked(Vec::len), id) {
        Ok(a) => s.attached.update(|v| v.push(a)),
        Err(e) => {
            toast(Toast::new(ToastKind::Warning, "Image not attached").description(e));
        }
    }
}

/// Adds file `bytes`, named `name`, to the composer, or says why not.
pub(crate) fn add_file(s: Pane, next: &Cell<u64>, name: String, bytes: Vec<u8>) {
    let (count, files) = s
        .attached_files
        .with_untracked(|v| (v.len(), v.iter().map(|f| f.bytes.len()).sum::<usize>()));
    // Images travel in the same message, so they count against the same budget.
    let images = s.attached.with_untracked(|v| {
        v.iter()
            .map(|a| a.input.data_base64.len() / 4 * 3)
            .sum::<usize>()
    });
    let refused = if count >= cove_proto::MAX_FILES {
        Some(format!(
            "At most {} files per prompt.",
            cove_proto::MAX_FILES
        ))
    } else if files.saturating_add(images).saturating_add(bytes.len()) > cove_proto::FILE_BUDGET {
        Some(format!(
            "Files and images of one prompt are at most {} together.",
            attach_files::human_size(cove_proto::FILE_BUDGET as u64)
        ))
    } else {
        None
    };
    if let Some(why) = refused {
        toast(Toast::new(ToastKind::Warning, "File not attached").description(why));
        return;
    }
    let id = next.get();
    next.set(id.wrapping_add(1));
    s.attached_files
        .update(|v| v.push(attach_files::AttachedFile { id, name, bytes }));
}

/// Opens the file chooser on its own thread; what it reads comes back through `app.picked`.
fn pick_images(app: &App) {
    let picked = app.picked.clone();
    let spawned = std::thread::Builder::new()
        .name("image-picker".to_owned())
        .spawn(move || {
            // The window closed: nothing to attach to.
            let _ = picked.send(attach_images::pick_files());
        });
    if let Err(e) = spawned {
        fail(format!("Could not open the file chooser: {e}"));
    }
}

/// Hands the clipboard's image, if it holds one, to `app.picked`; `true` when it did (the paste is then taken).
fn paste_image(app: &App) -> bool {
    let Some(image) = gui::clipboard::paste_image() else {
        return false;
    };
    let name = if image.mime == "image/jpeg" {
        "pasted.jpg"
    } else {
        "pasted.png"
    };
    // The window closed: nothing to attach to.
    let _ = app.picked.send(Ok(vec![(name.to_owned(), image.bytes)]));
    true
}

/// The composer's files, then its images, each with a remove button.
fn attachment_tray(s: Pane) -> Element {
    column(8.0)
        .child(show(
            move || !s.attached_files.with(Vec::is_empty),
            move || file_chips(s),
        ))
        .child(show(
            move || !s.attached.with(Vec::is_empty),
            move || image_thumbs(s),
        ))
        .into_element()
}

/// The composer's files as chips in one row, wrapping onto more lines when they do not fit.
fn file_chips(s: Pane) -> Element {
    dynamic_view(
        move || s.attached_files.get(),
        move |files: &Vec<attach_files::AttachedFile>| {
            let mut r = row(6.0).flex_wrap(true).width(pct(100.0));
            for f in files {
                let id = f.id;
                r = r.child(attach_files::chip(
                    &f.name,
                    f.size(),
                    button(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .aria_label("Remove file")
                        .child(icon(Icon::X).size(12.0))
                        .on_click(move |_| {
                            s.attached_files.update(|v| v.retain(|x| x.id != id));
                        })
                        .into_element(),
                ));
            }
            r.into_element()
        },
    )
    .into_element()
}

/// The composer's images as thumbnails.
fn image_thumbs(s: Pane) -> Element {
    row(8.0)
        .flex_wrap(true)
        .child(each(
            move || s.attached.get(),
            |a: &Attached| a.id,
            move |r| {
                dynamic_view(
                    move || r.item(),
                    move |a: &Attached| {
                        let id = a.id;
                        row(2.0)
                            .align_items(Align::Start)
                            .child(picture(&a.thumb, 64.0))
                            .child(
                                button(ButtonVariant::Ghost, ButtonSize::IconXs)
                                    .aria_label("Remove image")
                                    .child(icon(Icon::CircleX).size(14.0))
                                    .on_click(move |_| {
                                        s.attached.update(|v| v.retain(|x| x.id != id));
                                    }),
                            )
                    },
                )
            },
        ))
        .into_element()
}

/// The prompts on their way to `pane`'s session, as its chat shows them: `shown` gives the words for a prompt's
/// text, `None` for one this chat leaves out.
pub(crate) fn outgoing(
    s: State,
    pane: Pane,
    shown: impl Fn(&str) -> Option<String>,
) -> Vec<chat_parts::Outgoing> {
    let Some((host, session)) = pane.open.get() else {
        return Vec::new();
    };
    let to = crate::app::host_label(s, &host);
    s.sending.with(|v| {
        v.iter()
            .filter(|p| p.prompt.host == host && p.prompt.session == session)
            .filter_map(|p| {
                Some(chat_parts::Outgoing {
                    id: p.id,
                    text: shown(&p.prompt.text)?,
                    since: p.since,
                    to: to.clone(),
                })
            })
            .collect()
    })
}

/// Sends prompt `p` (its `error` unused); its chat shows it as sending until the host shows it. A host that is
/// not connected would hold it until it is, so it stays undelivered at once, offered for a retry.
pub(crate) fn send_prompt(app: &App, p: Undelivered) {
    let s = app.s;
    let up = s
        .hosts
        .with_untracked(|hs| hs.iter().any(|h| h.name == p.host && h.up));
    if up {
        let id = crate::app::next_id(app);
        gui::batch(|| {
            s.undelivered.set(None);
            s.sending.update(|v| {
                v.push(Sending {
                    id,
                    prompt: p.clone(),
                    since: crate::app::now_unix(),
                    delivered: false,
                });
            });
        });
        send(
            app,
            Cmd::Prompt {
                id,
                host: p.host,
                session: p.session,
                text: p.text,
                images: p.images,
                files: p.files,
            },
        );
    } else {
        let error = format!("{} is not connected", crate::app::host_label(s, &p.host));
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
        .child(
            icon(Icon::TriangleAlert)
                .size(16.0)
                .text_color(t.destructive),
        )
        .child(
            column(2.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .child(
                    text_bound(move || {
                        s.undelivered.with(|u| {
                            u.as_ref()
                                .map(|u| format!("Not delivered: {}", u.error))
                                .unwrap_or_default()
                        })
                    })
                    .text_size(13.0)
                    .font_weight(500)
                    .text_color(t.destructive),
                )
                .child(
                    text_bound(move || {
                        s.undelivered
                            .with(|u| u.as_ref().map(|u| u.text.clone()).unwrap_or_default())
                    })
                    .text_size(12.0)
                    .text_color(t.muted_foreground)
                    .truncate(true),
                ),
        )
        .child(
            button(ButtonVariant::Outline, ButtonSize::Xs)
                .child("Retry")
                .on_click(move |_| {
                    if let Some(u) = s.undelivered.get_untracked() {
                        send_prompt(&a, u);
                    }
                }),
        )
        .child(
            button(ButtonVariant::Ghost, ButtonSize::Xs)
                .child("Dismiss")
                .on_click(move |_| s.undelivered.set(None)),
        )
}
