//! The sidebar: "New session", hosts → projects → sessions, and at the foot "Add host" and this Mac's Tailscale
//! sign-in.
use cove_proto::{SessionInfo, SessionStatus};
use gui::component::{dynamic_view, show};
use gui::prelude::*;
use gui::{Color, Div, Element, Icon, Signal, div, icon, text, text_bound};
use shadcn::{
    ButtonSize, ButtonVariant, MenuItem, MenuItemVariant, button, dropdown_menu, dropdown_menu_content, dropdown_menu_item,
    dropdown_menu_trigger, theme, tooltip,
};

use crate::app::{
    App, GREEN, HostView, ProjectView, column, current_project, dot, new_project, new_session, open_session,
    open_url, row, status_color,
};
use crate::net::SignIn;
use crate::present;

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
    let start = button(ButtonVariant::Outline, ButtonSize::Sm)
        .icon_start(icon(Icon::Plus).size(14.0))
        .child("New session")
        .disabled(move || current_project(s).is_none())
        .on_click(move |_| {
            if let Some((host, project)) = current_project(a.s) {
                new_session(&a, host, project);
            }
        });
    row(8.0)
        .padding_x(16.0)
        .padding_top(14.0)
        .padding_bottom(10.0)
        .child(text("cove").font_weight(600).text_size(16.0).flex_grow(1.0))
        .child(
            tooltip(div().child(start), text("Open a session first: a new one starts in its project"))
                .enabled_when(move || current_project(s).is_none()),
        )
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
    let head = row(6.0)
        .padding_x(8.0)
        .padding_y(4.0)
        .margin_top(10.0)
        .on_hover(move |on| hovered.set(on))
        .child(
            row(6.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .cursor(Cursor::Pointer)
                .on_click(move |_| toggle(s, &key))
                .child(chevron(folded))
                .child(text(h.name.clone()).text_size(12.0).font_weight(600).text_color(t.muted_foreground).truncate(true).min_width(0.0))
                .child(tooltip(div().padding(3.0).child(dot(dot_color, 7.0)), text(word)))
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
        c = c.child(
            row(6.0)
                .padding_left(30.0)
                .padding_y(4.0)
                .child(text(if h.up { "No projects yet." } else { "Not connected." }).text_size(13.0).text_color(t.muted_foreground))
                .when(h.up, |r| {
                    r.child(button(ButtonVariant::Link, ButtonSize::Xs).child("New project").on_click(move |_| new_project(&a, &name)))
                }),
        );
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
        .padding_y(4.0)
        .radius(6.0)
        .background(move || hovered.get().then(|| theme().sidebar_accent.opacity(0.6)))
        .on_hover(move |on| hovered.set(on))
        .child(
            row(6.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .cursor(Cursor::Pointer)
                .on_click(move |_| toggle(s, &key))
                .child(chevron(folded))
                .child(icon(Icon::Folder).size(14.0).text_color(t.muted_foreground))
                .child(text(p.project.name.clone()).font_weight(500).truncate(true).min_width(0.0).flex_shrink(1.0))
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
            c = c.child(text("No sessions yet").text_size(12.0).text_color(t.muted_foreground).padding_left(52.0).padding_y(3.0));
        }
        for x in &p.sessions {
            c = c.child(session_row(app, host, x));
        }
    }
    c
}

fn session_row(app: &App, host: &str, x: &SessionInfo) -> Div {
    let t = theme();
    let open = app.s.open;
    let key = (host.to_owned(), x.id.clone());
    let selected = key.clone();
    let a = app.clone();
    let busy = matches!(x.status, SessionStatus::Running | SessionStatus::WaitingForUser);
    row(8.0)
        .margin_left(22.0)
        .padding_left(10.0)
        .padding_right(8.0)
        .padding_y(5.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .background(move || open.with(|o| o.as_ref() == Some(&selected)).then(|| theme().sidebar_accent))
        .on_click(move |_| open_session(&a, key.0.clone(), key.1.clone()))
        .child(dot(if busy { status_color(x.status) } else { t.muted_foreground.opacity(0.35) }, 6.0))
        .child(
            column(0.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .child(text(if x.title.is_empty() { "New session".to_owned() } else { x.title.clone() }).text_size(13.0).truncate(true))
                .when(busy, |c| c.child(text(present::status_word(x.status)).text_size(11.0).text_color(status_color(x.status)))),
        )
        .child({
            let (now, at) = (app.s.now, x.created_at.clone());
            text_bound(move || present::ago(&at, now.get()))
        }
        .text_size(11.0).text_color(t.muted_foreground).flex_shrink(0.0))
}

/// Add host, and this Mac's Tailscale sign-in: the host on this Mac works without it.
fn footer(app: App) -> Div {
    let t = theme();
    let s = app.s;
    let state = s.sign_in;
    let local = app.local;
    let add = button(ButtonVariant::Ghost, ButtonSize::Sm)
        .icon_start(icon(Icon::Plus).size(14.0))
        .child("Add host")
        .disabled(local)
        .on_click(move |_| s.add_host_open.set(true));
    column(6.0)
        .padding(10.0)
        .border_top(1.0)
        .border_color(t.sidebar_border)
        .child(
            row(0.0).child(
                tooltip(div().child(add), text("Tailscale is off: COVE_HOST_SOCKET points at a local host")).enabled_when(move || local),
            ),
        )
        .child(
            row(8.0)
                .padding_x(8.0)
                .child(dynamic_view(
                    move || state.get(),
                    |st: &SignIn| {
                        let c = match st {
                            SignIn::Authorized(_) | SignIn::Local => Color::hex(GREEN),
                            SignIn::NeedsLogin { .. } | SignIn::Failed(_) => Color::hex(crate::app::AMBER),
                            SignIn::Starting(_) => theme().muted_foreground.opacity(0.6),
                        };
                        dot(c, 6.0).into_element()
                    },
                ))
                .child(
                    text_bound(move || match state.get() {
                        SignIn::Local => "Local host (COVE_HOST_SOCKET)".to_owned(),
                        SignIn::Authorized(n) => format!("Tailscale: {n}"),
                        SignIn::Starting(n) if n.is_empty() => "Starting Tailscale…".to_owned(),
                        SignIn::Starting(n) => format!("Starting Tailscale node {n}…"),
                        SignIn::NeedsLogin { node, .. } => format!("{node} is not signed in"),
                        SignIn::Failed(e) => format!("Tailscale: {e}"),
                    })
                    .text_size(12.0)
                    .text_color(t.muted_foreground)
                    .truncate(true)
                    .min_width(0.0),
                ),
        )
        .child(show(
            move || matches!(state.get(), SignIn::NeedsLogin { .. }),
            move || {
                button(ButtonVariant::Outline, ButtonSize::Sm).child("Sign in to Tailscale").on_click(move |_| {
                    if let SignIn::NeedsLogin { url, .. } = state.get_untracked() {
                        open_url(&url);
                    }
                })
            },
        ))
}
