//! The sidebar: "New session", hosts → projects → sessions, and at the foot "Add host" and this Mac's Tailscale
//! sign-in.
use cove_proto::{
    ChildKind, ProjectId, SessionId, SessionInfo, SessionStatus, TerminalId, TerminalInfo,
    TerminalStatus,
};
use gui::component::{Row, dynamic_view, each, show};
use gui::prelude::*;
use gui::{Color, Div, Element, Icon, Signal, div, icon, text, text_bound};
use shadcn::{
    ButtonSize, ButtonVariant, MenuItem, MenuItemVariant, button, context_menu,
    context_menu_content, context_menu_item, context_menu_trigger, dropdown_menu,
    dropdown_menu_content, dropdown_menu_item, dropdown_menu_trigger, spinner, theme, tooltip,
};

use crate::app::{
    AMBER, App, BLUE, GREEN, HostView, ProjectView, archive_session, column, copy_session_link,
    current_project, dot, new_child, new_project, new_session, open_session, row, shown_session,
};
use crate::net::SignIn;
use crate::{present, settings};

pub(crate) const WIDTH: f32 = 280.0;

/// `full`: the whole screen, a narrow one's first page (`app::narrow`); beside the page otherwise.
pub(crate) fn sidebar(app: App, full: bool) -> Element {
    let t = theme();
    column(0.0)
        .named("sidebar")
        .width(if full { pct(100.0) } else { px(WIDTH) })
        .flex_shrink(0.0)
        .height(pct(100.0))
        .background(t.sidebar)
        .border_right(if full { 0.0 } else { 1.0 })
        .border_color(t.sidebar_border)
        .child(top(&app))
        .child(
            column(2.0)
                .flex_grow(1.0)
                .min_height(0.0)
                .overflow_y(Overflow::Scroll)
                .padding_x(8.0)
                .padding_bottom(12.0)
                .child(host_list(&app)),
        )
        .child(footer(app))
        .into_element()
}

/// "cove" and the New session button.
fn top(app: &App) -> Div {
    let s = app.s;
    let a = app.clone();
    let start = button(ButtonVariant::Ghost, ButtonSize::IconSm)
        .named("new-session")
        .aria_label("New session")
        .child(icon(Icon::Pencil).size(15.0))
        .disabled(move || current_project(s).is_none())
        .on_click(move |_| {
            if let Some((host, project)) = current_project(a.s) {
                new_session(&a, host, project);
            }
        });
    // Beside the window's buttons, on their line. The window's title bar: a press moves the window, a double click
    // zooms or minimizes it as the system setting says; the new-session button still takes its own presses.
    row(8.0)
        .window_drag(true)
        .height(crate::app::title_row_height)
        .padding_left(crate::app::title_row_start)
        .padding_right(10.0)
        .margin_bottom(6.0)
        .child(text("cove").font_weight(600).text_size(15.0).flex_grow(1.0))
        .child(tooltip(
            // The tooltip's trigger: a disabled button takes no hover of its own.
            div().aria_label("New session").child(start),
            text_bound(move || {
                if current_project(s).is_some() {
                    "New session"
                } else {
                    "Open a session first: a new one starts in its project"
                }
                .to_owned()
            }),
        ))
}

/// A small icon button, called `label`, that shows only while `hovered` holds.
fn hover_action(hovered: Signal<bool>, glyph: Icon, label: &'static str) -> shadcn::Button {
    button(ButtonVariant::Ghost, ButtonSize::IconXs)
        .aria_label(label)
        .child(icon(glyph).size(14.0))
        .opacity(move || if hovered.get() { 1.0 } else { 0.0 })
}

fn chevron(folded: bool) -> Element {
    icon(if folded {
        Icon::ChevronRight
    } else {
        Icon::ChevronDown
    })
    .size(14.0)
    .text_color(theme().muted_foreground)
    .into_element()
}

/// One row per host, kept by name: a write to `hosts` updates the rows in place, and only a host that comes or
/// goes mounts or leaves.
fn host_list(app: &App) -> Element {
    let (s, app) = (app.s, app.clone());
    column(2.0)
        .child(each(
            move || s.hosts.get(),
            |h: &HostView| h.name.clone(),
            move |r| host_section(&app, r),
        ))
        .into_element()
}

/// Whether the sidebar section `key` is folded. Tracks `folded`.
fn is_folded(s: crate::app::State, key: &str) -> bool {
    s.folded.with(|f| f.contains(key))
}

fn host_section(app: &App, r: Row<HostView, String>) -> Element {
    let t = theme();
    let s = app.s;
    let name = r.key();
    let key = format!("h:{name}");
    let hovered = Signal::new(false);
    let (a, host, h2) = (app.clone(), name.clone(), name.clone());
    let (a2, h3) = (app.clone(), name.clone());
    let glyph = if r.item_untracked().local {
        Icon::House
    } else {
        Icon::Cloud
    };
    let (k1, k2, k3) = (key.clone(), key.clone(), key);
    let head = row(8.0)
        .padding_left(8.0)
        .padding_right(4.0)
        .height(30.0)
        .margin_top(10.0)
        .on_hover(move |on| hovered.set(on))
        .child(
            row(8.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .cursor(Cursor::Pointer)
                .on_click(move |_| toggle(s, &k1))
                .child(icon(glyph).size(15.0).text_color(t.muted_foreground))
                .child(
                    text_bound(move || r.with_item(|h| h.label.clone()))
                        .text_size(13.0)
                        .font_weight(600)
                        .truncate(true)
                        .min_width(0.0),
                )
                // Only a host that is not answering says so.
                .child(show(
                    move || !r.with_item(|h| h.up),
                    move || {
                        tooltip(
                            div()
                                .padding(2.0)
                                .child(dot(theme().muted_foreground.opacity(0.6), 6.0)),
                            text("connecting…"),
                        )
                    },
                ))
                .child(show(move || is_folded(s, &k2), || chevron(true)))
                .child(div().flex_grow(1.0).height(20.0)),
        )
        .child(tooltip(
            hover_action(hovered, Icon::Plus, "New project")
                .named("host-new-project")
                .on_click(move |_| new_project(&a, &host)),
            text("New project"),
        ))
        .child(
            dropdown_menu()
                .child(dropdown_menu_trigger(
                    hover_action(hovered, Icon::Ellipsis, "Host actions").named("host-menu"),
                ))
                .child(
                    dropdown_menu_content()
                        .child(
                            dropdown_menu_item("Open from Claude Code", MenuItem::default())
                                .on_select(move |_| crate::claude_code::open(&a2, &h3))
                                .child("Open from Claude Code…"),
                        )
                        .child(
                            dropdown_menu_item("Restart host", MenuItem::default())
                                .on_select(move |_| s.restarting.set(Some(h2.clone())))
                                .child("Restart host…"),
                        ),
                ),
        );
    let app = app.clone();
    column(1.0)
        .child(head)
        .child(show(
            move || !is_folded(s, &k3),
            move || host_projects(&app, r),
        ))
        .into_element()
}

/// An unfolded host's projects, kept by id; "New project" or "Not connected" while it has none.
fn host_projects(app: &App, r: Row<HostView, String>) -> Div {
    let host = r.key();
    let (a, name) = (app.clone(), host.clone());
    let app = app.clone();
    column(1.0)
        .child(show(
            move || r.with_item(|h| h.projects.is_empty()),
            move || {
                let (a, name) = (a.clone(), name.clone());
                dynamic_view(
                    move || r.with_item(|h| h.up),
                    move |up| {
                        let muted = theme().muted_foreground;
                        if *up {
                            let (a, name) = (a.clone(), name.clone());
                            row(8.0)
                                .padding_left(8.0)
                                .height(30.0)
                                .radius(6.0)
                                .cursor(Cursor::Pointer)
                                .text_color(muted)
                                .on_click(move |_| new_project(&a, &name))
                                .child(icon(Icon::Plus).size(15.0))
                                .child(text("New project").text_size(13.0))
                        } else {
                            row(0.0)
                                .padding_left(8.0)
                                .height(30.0)
                                .child(text("Not connected").text_size(13.0).text_color(muted))
                        }
                    },
                )
            },
        ))
        .child(each(
            move || r.with_item(|h| h.projects.clone()),
            |p: &ProjectView| p.project.id.clone(),
            move |p| project_section(&app, &host, p),
        ))
}

fn toggle(s: crate::app::State, key: &str) {
    s.folded.update(|f| {
        if !f.remove(key) {
            f.insert(key.to_owned());
        }
    });
}

fn project_section(app: &App, host: &str, r: Row<ProjectView, ProjectId>) -> Div {
    let t = theme();
    let s = app.s;
    let id = r.key();
    let key = format!("p:{host}/{}", id.0);
    let hovered = Signal::new(false);
    let (a, h1, id1) = (app.clone(), host.to_owned(), id.clone());
    let (h2, id2) = (host.to_owned(), id);
    let (k1, k2, k3) = (key.clone(), key.clone(), key);
    let head = row(6.0)
        .padding_left(8.0)
        .padding_right(4.0)
        .height(26.0)
        .margin_top(6.0)
        .on_hover(move |on| hovered.set(on))
        .child(
            row(6.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .cursor(Cursor::Pointer)
                .on_click(move |_| toggle(s, &k1))
                .child(
                    text_bound(move || r.with_item(|p| p.project.name.clone()))
                        .text_size(12.0)
                        .font_weight(500)
                        .text_color(t.muted_foreground)
                        .truncate(true)
                        .min_width(0.0)
                        .flex_shrink(1.0),
                )
                .child(show(move || is_folded(s, &k2), || chevron(true)))
                .child(show(
                    move || r.with_item(|p| p.project.missing),
                    || {
                        tooltip(
                            div().child(
                                icon(Icon::TriangleAlert)
                                    .size(13.0)
                                    .text_color(theme().destructive),
                            ),
                            text("The folder is missing on the host"),
                        )
                    },
                ))
                .child(div().flex_grow(1.0).height(20.0)),
        )
        .child(add_menu(&a, hovered, h1, id1))
        .child(
            dropdown_menu()
                .child(dropdown_menu_trigger(
                    hover_action(hovered, Icon::Ellipsis, "Project actions").named("project-menu"),
                ))
                .child(
                    dropdown_menu_content().child(
                        dropdown_menu_item(
                            "Delete project",
                            MenuItem::default().variant(MenuItemVariant::Destructive),
                        )
                        .on_select(move |_| {
                            let name = r.item_untracked().project.name;
                            s.deleting.set(Some((h2.clone(), id2.clone(), name)));
                        })
                        .child("Delete project…"),
                    ),
                ),
        );
    let (app, host) = (app.clone(), host.to_owned());
    column(1.0).child(head).child(show(
        move || !is_folded(s, &k3),
        move || project_sessions(&app, &host, r),
    ))
}

/// The project row's "+": a menu of what can start in the project, a session or a terminal.
fn add_menu(app: &App, hovered: Signal<bool>, host: String, project: ProjectId) -> Element {
    let (a, b) = (app.clone(), app.clone());
    let (h2, p2) = (host.clone(), project.clone());
    dropdown_menu()
        .child(dropdown_menu_trigger(
            hover_action(hovered, Icon::Plus, "New").named("project-add"),
        ))
        .child(
            dropdown_menu_content()
                .child(
                    dropdown_menu_item("New session", MenuItem::default())
                        .on_select(move |_| new_session(&a, host.clone(), project.clone()))
                        .child(icon(Icon::Pencil).size(14.0))
                        .child("New session"),
                )
                .child(
                    dropdown_menu_item("New terminal", MenuItem::default())
                        .on_select(move |_| {
                            crate::terminal_page::new_terminal(&b, h2.clone(), p2.clone())
                        })
                        .child(icon(Icon::SquareTerminal).size(14.0))
                        .child("New terminal"),
                ),
        )
        .into_element()
}

/// An unfolded project's sessions, kept by id, then its terminals; "No sessions yet" while it has neither.
fn project_sessions(app: &App, host: &str, r: Row<ProjectView, ProjectId>) -> Div {
    let (app, host) = (app.clone(), host.to_owned());
    let (term_app, term_host) = (app.clone(), host.clone());
    column(1.0)
        .child(show(
            move || {
                r.with_item(|p| p.sessions.iter().all(|x| x.parent.is_some()) && p.terminals.is_empty())
            },
            || {
                text("No sessions yet")
                    .text_size(12.0)
                    .text_color(theme().muted_foreground)
                    .padding_left(8.0)
                    .padding_y(5.0)
            },
        ))
        .child(each(
            // Side chats open in their parent's side panel, not here.
            move || {
                r.with_item(|p| {
                    p.sessions
                        .iter()
                        .filter(|x| x.parent.is_none())
                        .cloned()
                        .collect::<Vec<_>>()
                })
            },
            |x: &SessionInfo| x.id.clone(),
            move |x| session_row(&app, &host, x),
        ))
        .child(each(
            move || r.with_item(|p| p.terminals.clone()),
            |x: &TerminalInfo| x.id.clone(),
            move |x| terminal_row(&term_app, &term_host, x),
        ))
}

/// A terminal's row: the terminal glyph (green while it runs), the program in front in monospace, its folder muted
/// after it, or "exited · 12m" once it ended; a right click closes it.
fn terminal_row(app: &App, host: &str, r: Row<TerminalInfo, TerminalId>) -> Element {
    let t = theme();
    let open = app.term.open;
    let key = (host.to_owned(), r.key());
    let (k1, k2, k3) = (key.clone(), key.clone(), key.clone());
    let (a, closer) = (app.clone(), app.clone());
    let hovered = Signal::new(false);
    let now = app.s.now;
    let ended = move || r.with_item(|x| matches!(x.status, TerminalStatus::Exited { .. }));
    let (muted, fg) = (t.muted_foreground, t.foreground);
    let area = row(8.0)
        .named("terminal-row")
        .flex_grow(1.0)
        .min_width(0.0)
        .padding_left(6.0)
        .padding_right(8.0)
        .height(34.0)
        .radius(8.0)
        .border(1.0)
        .cursor(Cursor::Pointer)
        .on_hover(move |on| hovered.set(on))
        .background({
            let (accent, hover) = (t.sidebar_accent, t.sidebar_accent.opacity(0.5));
            move || {
                if open.with(|o| o.as_ref() == Some(&k1)) {
                    Some(accent)
                } else {
                    hovered.get().then_some(hover)
                }
            }
        })
        .border_color({
            let (line, none) = (t.sidebar_border, Color::TRANSPARENT);
            move || if open.with(|o| o.as_ref() == Some(&k2)) { line } else { none }
        })
        .on_click(move |_| crate::terminal_page::open_terminal(&a, k3.0.clone(), k3.1.clone()))
        .child(
            div()
                .size(20.0)
                .flex_shrink(0.0)
                .display(Display::Flex)
                .align_items(Align::Center)
                .justify_content(Justify::Center)
                .child(dynamic_view(ended, |ended: &bool| {
                    let t = theme();
                    icon(Icon::SquareTerminal)
                        .size(15.0)
                        .text_color(if *ended { t.muted_foreground } else { Color::hex(0x4ade80) })
                        .into_element()
                })),
        )
        .child(
            row(6.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .child(
                    text_bound(move || r.with_item(|x| x.title.clone()))
                        .text_size(13.0)
                        .font_family(FontFamily::GEIST_MONO)
                        .text_color(move || if ended() { muted } else { fg })
                        .flex_shrink(0.0)
                        .max_width(pct(60.0))
                        .truncate(true),
                )
                .child(
                    text_bound(move || r.with_item(|x| crate::terminal_page::row_detail(x, now.get())))
                        .text_size(11.0)
                        .text_color(t.muted_foreground)
                        .truncate(true)
                        .min_width(0.0),
                ),
        );
    context_menu()
        .child(context_menu_trigger(area))
        .child(
            context_menu_content().child(
                context_menu_item(
                    "Close terminal",
                    MenuItem::default().variant(MenuItemVariant::Destructive),
                )
                .on_select(move |_| crate::terminal_page::close_terminal(&closer, key.clone()))
                .child(icon(Icon::X).size(14.0))
                .child("Close terminal"),
            ),
        )
        .into_element()
}

/// A session's row; a right click on it offers "Copy link", "Fork" (from its latest point) and "Archive".
fn session_row(app: &App, host: &str, r: Row<SessionInfo, SessionId>) -> Element {
    let t = theme();
    let st = app.s;
    let key = (host.to_owned(), r.key());
    let selected = key.clone();
    let a = app.clone();
    let selected2 = selected.clone();
    let hovered = Signal::new(false);
    let (archiver, archived) = (app.clone(), key.clone());
    let copied = key.clone();
    let (forker, forked) = (app.clone(), key.clone());
    let sealed = key.clone();
    let (now, at) = (app.s.now, r.item_untracked().created_at);
    // The page shows the session, not a terminal over it.
    let term = app.term.open;
    let shown = move |key: &(String, SessionId)| {
        term.with(Option::is_none) && shown_session(st).as_ref() == Some(key)
    };
    let area = row(8.0)
        .named("session-row")
        .position(Position::Relative)
        .flex_grow(1.0)
        .min_width(0.0)
        .padding_left(6.0)
        .padding_right(8.0)
        .height(34.0)
        .radius(8.0)
        .border(1.0)
        .cursor(Cursor::Pointer)
        .on_hover(move |on| hovered.set(on))
        .background({
            let (accent, hover) = (t.sidebar_accent, t.sidebar_accent.opacity(0.5));
            move || {
                if shown(&selected) {
                    Some(accent)
                } else {
                    hovered.get().then_some(hover)
                }
            }
        })
        .border_color({
            let (line, none) = (t.sidebar_border, Color::TRANSPARENT);
            move || {
                if shown(&selected2) {
                    line
                } else {
                    none
                }
            }
        })
        .on_click(move |_| open_session(&a, key.0.clone(), key.1.clone()))
        .child(dynamic_view(
            move || r.with_item(|x| (x.status, x.shells)),
            |(status, shells)| status_glyph(*status, *shells),
        ))
        .child(
            text_bound(move || {
                r.with_item(|x| {
                    if x.title.is_empty() {
                        "New session".to_owned()
                    } else {
                        x.title.clone()
                    }
                })
            })
            .text_size(13.0)
            // A session that waits for the user stands out from the rest.
            .font_weight(move || {
                if r.with_item(|x| x.status == SessionStatus::WaitingForUser) {
                    600
                } else {
                    400
                }
            })
            .truncate(true)
            .min_width(0.0)
            .flex_grow(1.0),
        )
        .child(
            row(0.0).flex_shrink(0.0).child(
                text_bound(move || present::ago(&at, now.get()))
                    .text_size(11.0)
                    .text_color(t.muted_foreground),
            ),
        )
        .child(show(
            move || st.archiving.with(|a| a.contains(&sealed)),
            archiving_seal,
        ));
    context_menu()
        .child(context_menu_trigger(area))
        .child(
            context_menu_content()
                .child(
                    context_menu_item("Copy link", MenuItem::default())
                        .on_select(move |_| copy_session_link(&copied.0, &copied.1))
                        .child(icon(Icon::Copy).size(14.0))
                        .child("Copy link"),
                )
                .child(
                    context_menu_item("Fork", MenuItem::default())
                        .on_select(move |_| {
                            new_child(
                                &forker,
                                forked.0.clone(),
                                forked.1.clone(),
                                ChildKind::Fork,
                                None,
                            )
                        })
                        .child(icon(Icon::GitBranch).size(14.0))
                        .child("Fork"),
                )
                .child(
                    context_menu_item("Archive", MenuItem::default())
                        .on_select(move |_| {
                            archive_session(&archiver, archived.0.clone(), archived.1.clone())
                        })
                        .child(icon(Icon::Archive).size(14.0))
                        .child("Archive"),
                ),
        )
        .into_element()
}

/// Covers a session's row while its host archives it: the row stays readable underneath and takes no clicks.
fn archiving_seal() -> Div {
    let t = theme();
    row(0.0)
        .named("archiving-seal")
        .position(Position::Absolute)
        .inset(0.0)
        .radius(8.0)
        .padding_right(6.0)
        .justify_content(Justify::End)
        .background(t.sidebar.opacity(0.6))
        .cursor(Cursor::Default)
        .on_click(|_| {})
        .child(
            row(5.0)
                .height(22.0)
                .padding_left(8.0)
                .padding_right(8.0)
                .radius(11.0)
                .border(1.0)
                .border_color(t.sidebar_border)
                .background(t.sidebar)
                .child(spinner().size(12.0).text_color(t.muted_foreground))
                .child(
                    text("Archiving…")
                        .text_size(11.0)
                        .text_color(t.muted_foreground),
                ),
        )
}

/// The status in front of a session, one shape per state, named in words on hover:
/// a blue spinner while it runs, an amber "!" while it waits for the user, a muted check once done
/// (a terminal with a green dot while its shells still run), a dashed circle once stopped.
fn status_glyph(status: SessionStatus, shells: u32) -> Div {
    let muted = theme().muted_foreground;
    let (glyph, label) = match status {
        SessionStatus::Running => (
            spinner()
                .size(15.0)
                .text_color(Color::hex(BLUE))
                .into_element(),
            "Running".to_owned(),
        ),
        SessionStatus::WaitingForUser => (
            icon(Icon::CircleAlert)
                .size(15.0)
                .text_color(Color::hex(AMBER))
                .into_element(),
            "Waiting for you".to_owned(),
        ),
        SessionStatus::Idle if shells > 0 => (
            live_shells_glyph().into_element(),
            format!("Done · {}", shells_running(shells)),
        ),
        SessionStatus::Idle => (
            icon(Icon::CircleCheck)
                .size(15.0)
                .text_color(muted)
                .into_element(),
            "Done".to_owned(),
        ),
        SessionStatus::Stopped => (
            icon(Icon::CircleDashed)
                .size(15.0)
                .text_color(muted)
                .into_element(),
            "Stopped".to_owned(),
        ),
    };
    let frame = div()
        .size(20.0)
        .flex_shrink(0.0)
        .display(Display::Flex)
        .align_items(Align::Center)
        .justify_content(Justify::Center)
        .child(glyph);
    div().flex_shrink(0.0).child(tooltip(frame, text(label)))
}

/// A terminal with a green live dot: Claude is done, the session's shells still run.
fn live_shells_glyph() -> Div {
    let t = theme();
    div()
        .position(Position::Relative)
        .child(
            icon(Icon::SquareTerminal)
                .size(15.0)
                .text_color(t.muted_foreground),
        )
        .child(
            dot(Color::hex(GREEN), 6.0)
                .position(Position::Absolute)
                .right(-1.0)
                .bottom(-1.0),
        )
}

/// "1 shell running", "2 shells running".
fn shells_running(n: u32) -> String {
    if n == 1 {
        "1 shell running".to_owned()
    } else {
        format!("{n} shells running")
    }
}

/// Settings, and this Mac's Tailscale sign-in while it needs the user.
fn footer(app: App) -> Div {
    let t = theme();
    let s = app.s;
    let state = s.sign_in;
    column(6.0)
        .padding(10.0)
        .padding_bottom(|| crate::app::bottom_gap(10.0))
        .border_top(1.0)
        .border_color(t.sidebar_border)
        .child(show(
            move || state.with(settings::needs_attention),
            move || {
                column(6.0)
                    .padding_x(8.0)
                    .padding_bottom(4.0)
                    .child(settings::sign_in_line(s))
                    .child(show(
                        move || matches!(state.get(), SignIn::NeedsLogin { .. }),
                        move || settings::sign_in_button(s),
                    ))
            },
        ))
        .child(
            row(0.0).child(
                button(ButtonVariant::Ghost, ButtonSize::Sm)
                    .named("open-settings")
                    .icon_start(icon(Icon::Settings).size(14.0))
                    .child("Settings")
                    .on_click(move |_| s.settings_open.set(true)),
            ),
        )
}
