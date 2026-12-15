//! The sidebar: "New session", hosts → projects → sessions, and at the foot "Add host" and this Mac's Tailscale
//! sign-in.
use cove_proto::{SessionInfo, SessionStatus};
use gui::component::{dynamic_view, show};
use gui::prelude::*;
use gui::{Color, Div, Element, Icon, Signal, div, icon, text, text_bound};
use shadcn::{
    ButtonSize, ButtonVariant, MenuItem, MenuItemVariant, button, context_menu, context_menu_content, context_menu_item,
    context_menu_trigger, dropdown_menu, dropdown_menu_content, dropdown_menu_item, dropdown_menu_trigger, theme, tooltip,
};

use crate::app::{
    App, GREEN, HostView, ProjectView, archive_session, column, current_project, dot, new_project, new_session,
    open_session, row, status_color,
};
use crate::net::SignIn;
use crate::{present, settings};

pub(crate) const WIDTH: f32 = 280.0;

pub(crate) fn sidebar(app: App) -> Element {
    let t = theme();
    let s = app.s;
    let list = app.clone();
    column(0.0)
        .named("sidebar")
        .width(WIDTH)
        .flex_shrink(0.0)
        .height(pct(100.0))
        .background(t.sidebar)
        .border_right(1.0)
        .border_color(t.sidebar_border)
        .child(top(&app))
        .child(
            column(2.0)
                .flex_grow(1.0)
                .min_height(0.0)
                .overflow_y(Overflow::Scroll)
                .padding_x(8.0)
                .padding_bottom(12.0)
                .child(dynamic_view(move || (s.hosts.get(), s.folded.get()), move |(hosts, _)| host_list(&list, hosts))),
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
        .child(icon(Icon::Pencil).size(15.0))
        .disabled(move || current_project(s).is_none())
        .on_click(move |_| {
            if let Some((host, project)) = current_project(a.s) {
                new_session(&a, host, project);
            }
        });
    row(8.0)
        .padding_left(16.0)
        .padding_right(10.0)
        .padding_top(14.0)
        .padding_bottom(6.0)
        .child(text("cove").font_weight(600).text_size(15.0).flex_grow(1.0))
        .child(tooltip(
            div().child(start),
            text_bound(move || {
                if current_project(s).is_some() { "New session" } else { "Open a session first: a new one starts in its project" }
                    .to_owned()
            }),
        ))
}

/// A small icon button that shows only while `hovered` holds.
fn hover_action(hovered: Signal<bool>, glyph: Icon) -> shadcn::Button {
    button(ButtonVariant::Ghost, ButtonSize::IconXs)
        .child(icon(glyph).size(14.0))
        .opacity(move || if hovered.get() { 1.0 } else { 0.0 })
}

fn chevron(folded: bool) -> Element {
    icon(if folded { Icon::ChevronRight } else { Icon::ChevronDown }).size(14.0).text_color(theme().muted_foreground).into_element()
}

fn host_list(app: &App, hosts: &[HostView]) -> Element {
    let mut list = column(2.0);
    for h in hosts {
        list = list.child(host_section(app, h));
    }
    list.into_element()
}

fn host_section(app: &App, h: &HostView) -> Element {
    let t = theme();
    let s = app.s;
    let key = format!("h:{}", h.name);
    let folded = s.folded.with_untracked(|f| f.contains(&key));
    let hovered = Signal::new(false);
    let (dot_color, word) = if h.up { (Color::hex(GREEN), "connected") } else { (t.muted_foreground.opacity(0.6), "connecting…") };
    let (a, name) = (app.clone(), h.name.clone());
    let glyph = if h.name == crate::hosts::THIS_MAC { Icon::House } else { Icon::Cloud };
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
                .on_click(move |_| toggle(s, &key))
                .child(icon(glyph).size(15.0).text_color(t.muted_foreground))
                .child(text(present::host_label(&h.name)).text_size(13.0).font_weight(600).truncate(true).min_width(0.0))
                // Only a host that is not answering says so.
                .when(!h.up, |r| r.child(tooltip(div().padding(2.0).child(dot(dot_color, 6.0)), text(word))))
                .when(folded, |r| r.child(chevron(true)))
                .child(div().flex_grow(1.0).height(20.0)),
        )
        .child(tooltip(
            hover_action(hovered, Icon::Plus).named("host-new-project").on_click(move |_| new_project(&a, &name)),
            text("New project"),
        ));
    let mut c = column(1.0).child(head);
    if folded {
        return c.into_element();
    }
    if h.projects.is_empty() {
        let (a, name) = (app.clone(), h.name.clone());
        let muted = t.muted_foreground;
        c = c.child(if h.up {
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
            row(0.0).padding_left(8.0).height(30.0).child(text("Not connected").text_size(13.0).text_color(muted))
        });
    }
    for p in &h.projects {
        c = c.child(project_section(app, &h.name, p));
    }
    c.into_element()
}

fn toggle(s: crate::app::State, key: &str) {
    s.folded.update(|f| {
        if !f.remove(key) {
            f.insert(key.to_owned());
        }
    });
}

fn project_section(app: &App, host: &str, p: &ProjectView) -> Div {
    let t = theme();
    let s = app.s;
    let key = format!("p:{host}/{}", p.project.id.0);
    let folded = s.folded.with_untracked(|f| f.contains(&key));
    let hovered = Signal::new(false);
    let (a, h1, id1) = (app.clone(), host.to_owned(), p.project.id.clone());
    let del = (host.to_owned(), p.project.id.clone(), p.project.name.clone());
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
                .on_click(move |_| toggle(s, &key))
                .child(
                    text(p.project.name.clone())
                        .text_size(12.0)
                        .font_weight(500)
                        .text_color(t.muted_foreground)
                        .truncate(true)
                        .min_width(0.0)
                        .flex_shrink(1.0),
                )
                .when(folded, |r| r.child(chevron(true)))
                .when(p.project.missing, |r| {
                    r.child(tooltip(
                        div().child(icon(Icon::TriangleAlert).size(13.0).text_color(t.destructive)),
                        text("The folder is missing on the host"),
                    ))
                })
                .child(div().flex_grow(1.0).height(20.0)),
        )
        .child(tooltip(
            hover_action(hovered, Icon::Plus).named("project-new-session").on_click(move |_| new_session(&a, h1.clone(), id1.clone())),
            text("New session"),
        ))
        .child(
            dropdown_menu()
                .child(dropdown_menu_trigger(hover_action(hovered, Icon::Ellipsis).named("project-menu")))
                .child(
                    dropdown_menu_content().child(
                        dropdown_menu_item("Delete project", MenuItem::default().variant(MenuItemVariant::Destructive))
                            .on_select(move |_| s.deleting.set(Some(del.clone())))
                            .child("Delete project…"),
                    ),
                ),
        );
    let mut c = column(1.0).child(head);
    if !folded {
        if p.sessions.is_empty() {
            c = c.child(text("No sessions yet").text_size(12.0).text_color(t.muted_foreground).padding_left(8.0).padding_y(5.0));
        }
        for x in &p.sessions {
            c = c.child(session_row(app, host, x));
        }
    }
    c
}

/// A session's row; a right click on it offers "Archive".
fn session_row(app: &App, host: &str, x: &SessionInfo) -> Element {
    let t = theme();
    let open = app.s.open;
    let key = (host.to_owned(), x.id.clone());
    let selected = key.clone();
    let a = app.clone();
    let busy = matches!(x.status, SessionStatus::Running | SessionStatus::WaitingForUser);
    let selected2 = selected.clone();
    let hovered = Signal::new(false);
    let (archiver, archived) = (app.clone(), key.clone());
    let area = row(8.0)
        .named("session-row")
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
                if open.with(|o| o.as_ref() == Some(&selected)) {
                    Some(accent)
                } else {
                    hovered.get().then_some(hover)
                }
            }
        })
        .border_color({
            let (line, none) = (t.sidebar_border, Color::TRANSPARENT);
            move || if open.with(|o| o.as_ref() == Some(&selected2)) { line } else { none }
        })
        .on_click(move |_| open_session(&a, key.0.clone(), key.1.clone()))
        .child(session_glyph())
        .child(
            text(if x.title.is_empty() { "New session".to_owned() } else { x.title.clone() })
                .text_size(13.0)
                .truncate(true)
                .min_width(0.0)
                .flex_grow(1.0),
        )
        .child(if busy {
            row(5.0)
                .flex_shrink(0.0)
                .child(dot(status_color(x.status), 6.0))
                .child(text(present::status_word(x.status)).text_size(11.0).text_color(status_color(x.status)))
        } else {
            let (now, at) = (app.s.now, x.created_at.clone());
            row(0.0)
                .flex_shrink(0.0)
                .child(text_bound(move || present::ago(&at, now.get())).text_size(11.0).text_color(t.muted_foreground))
        });
    context_menu()
        .child(context_menu_trigger(area))
        .child(
            context_menu_content().child(
                context_menu_item("Archive", MenuItem::default())
                    .on_select(move |_| archive_session(&archiver, archived.0.clone(), archived.1.clone()))
                    .child(icon(Icon::Archive).size(14.0))
                    .child("Archive"),
            ),
        )
        .into_element()
}

/// The tile in front of a Claude Code session.
fn session_glyph() -> Div {
    div()
        .size(20.0)
        .radius(5.0)
        .flex_shrink(0.0)
        .background(Color::hex(CLAUDE))
        .display(Display::Flex)
        .align_items(Align::Center)
        .justify_content(Justify::Center)
        .child(icon(Icon::Sparkles).size(12.0).text_color(Color::WHITE))
}

/// Claude's own orange.
const CLAUDE: u32 = 0xd9_77_57;

/// Settings, and this Mac's Tailscale sign-in while it needs the user.
fn footer(app: App) -> Div {
    let t = theme();
    let s = app.s;
    let state = s.sign_in;
    column(6.0)
        .padding(10.0)
        .border_top(1.0)
        .border_color(t.sidebar_border)
        .child(show(
            move || state.with(settings::needs_attention),
            move || column(6.0).padding_x(8.0).padding_bottom(4.0).child(settings::sign_in_line(s)).child(show(
                move || matches!(state.get(), SignIn::NeedsLogin { .. }),
                move || settings::sign_in_button(s),
            )),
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
