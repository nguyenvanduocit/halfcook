//! The window: the sign-in screen, the sidebar of hosts → projects → sessions, and the open session's
//! conversation. State lives in signals; the network thread reports through a mailbox.
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use chatcn::composer::{PromptEditor, PromptInputProps, PromptSubmit, SendStatus, prompt_input};
use chatcn::content::{MarkdownProps, markdown};
use cove_proto::{
    ControlPush, ElicitationAction, EventKind, ImageId, ImageInput, PermissionDecision, Project, ProjectId, Request,
    RequestId, SessionEvent, SessionId, SessionInfo, SessionStatus,
};
use gui::component::{dynamic_view, each, show};
use gui::prelude::*;
use gui::events::{Key, KeyEvent};
use gui::mailbox::Sender;
use gui::{Color, Div, Element, ImageSource, ScrollHandle, Signal, div, image, text, text_bound};
use serde_json::Value;
use shadcn::{
    BadgeVariant, ButtonSize, ButtonVariant, MenuItem, MenuItemVariant, badge, button, checkbox, dropdown_menu,
    dropdown_menu_content, dropdown_menu_item, dropdown_menu_trigger, input, native_select, native_select_option, theme,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::diff::{FileDiff, Line, ToolBody};
use crate::hosts::{Remembered, state_dir};
use crate::attach_images::{self, Attached};
use crate::net::{Cmd, Folders, Note, SignIn};
use crate::notify_rules;
use crate::present::{self, Picked};
use crate::view::{Item, PendingCard, ToolResult, Transcript};

/// Longest text shown in a tool body or result before it is cut.
const MAX_TOOL_TEXT: usize = 6000;
/// Most diff or listing lines shown per tool call.
const MAX_LINES: usize = 400;

const GREEN: u32 = 0x16a34a;
const BLUE: u32 = 0x2563eb;
const AMBER: u32 = 0xd97706;

#[derive(Debug, Clone, PartialEq)]
struct ProjectView {
    project: Project,
    sessions: Vec<SessionInfo>,
}

#[derive(Debug, Clone, PartialEq)]
struct HostView {
    name: String,
    up: bool,
    projects: Vec<ProjectView>,
}

// Strings, bools and enums only: equality is total.
impl Eq for HostView {}

/// A transcript item as a list row. Its only floats are costs, never NaN, so equality is total.
#[derive(Debug, Clone, PartialEq)]
struct Shown(Item);

impl Eq for Shown {}

/// An image of a sent message, by its id.
#[derive(Debug, Clone, PartialEq)]
enum Shot {
    Loading,
    Ready(ImageSource),
    Failed(String),
}

// The pixels compare by identity, which is an equivalence.
impl Eq for Shot {}

/// Where a notification click asks to go: a host and one of its sessions.
type Clicks = Sender<(String, SessionId)>;

/// Every signal of the window.
#[derive(Clone, Copy)]
struct State {
    remembered: Signal<Remembered>,
    sign_in: Signal<SignIn>,
    hosts: Signal<Vec<HostView>>,
    open: Signal<Option<(String, SessionId)>>,
    transcript: Signal<Transcript>,
    older_done: Signal<bool>,
    loading_older: Signal<bool>,
    notice: Signal<Option<String>>,
    composer: Signal<String>,
    mode: Signal<String>,
    form_host: Signal<Option<String>>,
    pf_name: Signal<String>,
    pf_path: Signal<String>,
    pf_create: Signal<bool>,
    pf_error: Signal<Option<String>>,
    /// The folder picker's listing; `None` while it is closed.
    pf_browse: Signal<Option<Result<Folders, String>>>,
    /// Images waiting in the composer, and why the last one was refused.
    attached: Signal<Vec<Attached>>,
    attach_error: Signal<Option<String>>,
    /// Images of sent messages, by id.
    images: Signal<BTreeMap<String, Shot>>,
    new_host: Signal<String>,
    /// Each session's last known status by (host, session id), from every status push and, for sessions not
    /// yet in it, from session lists: the notification rules compare against it.
    statuses: Signal<BTreeMap<(String, String), SessionStatus>>,
    /// The last prompt that did not reach its host, offered for a retry.
    undelivered: Signal<Option<Undelivered>>,
    /// The project whose deletion waits for a confirmation.
    deleting: Signal<Option<(String, ProjectId)>>,
    /// The session open when cove last ran: opened once its host lists it, forgotten if the host doesn't.
    reopen: Signal<Option<(String, SessionId)>>,
}

/// A prompt the host did not get, all of it, and why.
#[derive(Clone, Debug, PartialEq)]
struct Undelivered {
    host: String,
    session: SessionId,
    text: String,
    images: Vec<ImageInput>,
    error: String,
}

#[derive(Clone)]
struct App {
    s: State,
    net: UnboundedSender<Cmd>,
    remembered_path: Rc<PathBuf>,
    /// Talking to a host on this machine through `COVE_HOST_SOCKET` (no Tailscale).
    local: bool,
    /// The next composer image's id.
    next_image: Rc<Cell<u64>>,
}

/// The app's root render: in its scope, the theme, the state, the network thread and the window's content.
/// `local`: a host's unix socket to use instead of Tailscale.
pub fn setup(local: Option<PathBuf>) -> impl FnOnce() -> Element + Clone + 'static {
    move || {
        gui::component::once::component(move || {
            shadcn::install(shadcn::Theme::default(), shadcn::VEGA);
            chatcn::theme::install(chatcn::Preset::Ink.into());
            root(start(local))
        })
        .into_element()
    }
}

/// The state, the mailbox the network thread reports to, and the network thread; reopens the last session.
fn start(local: Option<PathBuf>) -> App {
    let path = state_dir().join(if local.is_some() { "dev-hosts.json" } else { "hosts.json" });
    let remembered = Remembered::load(&path);
    let names: Vec<String> = if local.is_some() { vec!["local".to_owned()] } else { remembered.hosts.clone() };
    let last = remembered.last_session.clone().filter(|(h, _)| names.contains(h));
    let s = State {
        remembered: Signal::new(remembered),
        sign_in: Signal::new(SignIn::Starting(String::new())),
        hosts: Signal::new(names.iter().map(|n| HostView { name: n.clone(), up: false, projects: vec![] }).collect()),
        open: Signal::new(None),
        transcript: Signal::new(Transcript::default()),
        older_done: Signal::new(false),
        loading_older: Signal::new(false),
        notice: Signal::new(None),
        composer: Signal::new(String::new()),
        mode: Signal::new("default".to_owned()),
        form_host: Signal::new(None),
        pf_name: Signal::new(String::new()),
        pf_path: Signal::new(String::new()),
        pf_create: Signal::new(true),
        pf_error: Signal::new(None),
        pf_browse: Signal::new(None),
        attached: Signal::new(Vec::new()),
        attach_error: Signal::new(None),
        images: Signal::new(BTreeMap::new()),
        new_host: Signal::new(String::new()),
        statuses: Signal::new(BTreeMap::new()),
        undelivered: Signal::new(None),
        deleting: Signal::new(None),
        reopen: Signal::new(last),
    };
    let (tx, rx): (UnboundedSender<Cmd>, UnboundedReceiver<Cmd>) = unbounded_channel();
    let app = App { s, net: tx, remembered_path: Rc::new(path), local: local.is_some(), next_image: Rc::new(Cell::new(0)) };
    let opener = app.clone();
    let clicks: Clicks = gui::mailbox(move |(host, session): (String, SessionId)| open_session(&opener, host, session));
    let handler = app.clone();
    let mail = gui::mailbox(move |n: Note| on_note(&handler, &clicks, n));
    crate::net::start(local, names, rx, move |n| {
        // The window closed: nothing is listening any more.
        let _ = mail.send(n);
    });
    app
}

/// Forgets the remembered last session.
fn forget_last(app: &App) {
    app.s.reopen.set(None);
    app.s.remembered.update(|r| r.last_session = None);
    save_remembered(app);
}

// ── state changes ────────────────────────────────────────────────────────────

fn on_note(app: &App, clicks: &Clicks, n: Note) {
    let s = app.s;
    match n {
        Note::SignIn(state) => s.sign_in.set(state),
        Note::Connected { host, up } => with_host(s, &host, |h| h.up = up),
        Note::Projects { host, projects } => with_host(s, &host, |h| {
            let old = std::mem::take(&mut h.projects);
            h.projects = projects
                .into_iter()
                .map(|p| {
                    let sessions = old.iter().find(|o| o.project.id == p.id).map(|o| o.sessions.clone()).unwrap_or_default();
                    ProjectView { project: p, sessions }
                })
                .collect();
        }),
        Note::Sessions { host, project, sessions } => {
            relist_if_unknown(app, &host, &project);
            s.statuses.update(|m| {
                for x in &sessions {
                    m.entry((host.clone(), x.id.0.clone())).or_insert(x.status);
                }
            });
            let wanted = s.reopen.get_untracked().filter(|(h, id)| *h == host && sessions.iter().any(|x| x.id == *id));
            with_host(s, &host, |h| {
                if let Some(p) = h.projects.iter_mut().find(|p| p.project.id == project) {
                    p.sessions = sessions;
                }
            });
            if let Some((h, id)) = wanted {
                s.reopen.set(None);
                open_session(app, h, id);
            }
        }
        // The host listed everything and the last session was not among it: it was deleted.
        Note::Listed { host } => {
            if s.reopen.get_untracked().is_some_and(|(h, _)| h == host) {
                forget_last(app);
            }
        }
        Note::Undelivered { host, session, text, images, error } => {
            s.undelivered.set(Some(Undelivered { host, session, text, images, error }));
        }
        Note::ProjectDeleted { host, project } => {
            let mut gone = Vec::new();
            with_host(s, &host, |h| {
                if let Some(i) = h.projects.iter().position(|p| p.project.id == project) {
                    gone = h.projects.remove(i).sessions.into_iter().map(|x| x.id).collect();
                }
            });
            if s.open.with_untracked(|o| o.as_ref().is_some_and(|(h, id)| *h == host && gone.contains(id))) {
                s.open.set(None);
            }
            if s.remembered.with_untracked(|r| r.last_session.as_ref().is_some_and(|(h, id)| *h == host && gone.contains(id))) {
                forget_last(app);
            }
        }
        Note::Status { host, push } => {
            if let ControlPush::StatusChanged { project, .. } = &push {
                relist_if_unknown(app, &host, project);
            }
            status_changed(app, clicks, &host, &push);
        }
        Note::ProjectCreated { host, .. } if s.form_host.get_untracked().as_deref() != Some(host.as_str()) => {}
        Note::ProjectCreated { error: Some(e), .. } => s.pf_error.set(Some(e)),
        Note::ProjectCreated { error: None, .. } => gui::batch(|| {
            s.form_host.set(None);
            s.pf_browse.set(None);
            s.pf_name.set(String::new());
            s.pf_path.set(String::new());
            s.pf_error.set(None);
        }),
        Note::SessionCreated { host, session } => {
            let id = session.id.clone();
            with_host(s, &host, |h| {
                if let Some(p) = h.projects.iter_mut().find(|p| p.project.id == session.project_id)
                    && !p.sessions.iter().any(|x| x.id == session.id)
                {
                    p.sessions.insert(0, session);
                }
            });
            open_session(app, host, id);
        }
        Note::Event { host, ev } => {
            if is_open(s, &host, &ev.session) {
                fetch_images(app, &host, std::slice::from_ref(&ev));
                s.transcript.update(|t| t.apply(ev));
            }
        }
        Note::Older { host, session, events } => {
            if is_open(s, &host, &session) {
                fetch_images(app, &host, &events);
                gui::batch(|| {
                    if events.is_empty() {
                        s.older_done.set(true);
                    } else {
                        s.transcript.update(|t| t.prepend(events));
                    }
                    s.loading_older.set(false);
                });
            }
        }
        Note::Folders { host, listing } => {
            if s.form_host.get_untracked().as_deref() == Some(host.as_str()) {
                s.pf_browse.set(Some(listing));
            }
        }
        Note::Image { image, shown } => s.images.update(|m| {
            m.insert(image.0, shown.map_or_else(Shot::Failed, Shot::Ready));
        }),
        Note::Failed(message) => s.notice.set(Some(message)),
    }
}

/// A session's status changed: the sidebar shows it, and a notification tells of it when the rules say so.
/// A push named a project the sidebar does not hold (another client made it): list the host again, which
/// brings the project and its sessions.
fn relist_if_unknown(app: &App, host: &str, project: &ProjectId) {
    let known = app.s.hosts.with_untracked(|hs| {
        hs.iter().filter(|h| h.name == host).flat_map(|h| &h.projects).any(|p| p.project.id == *project)
    });
    if !known {
        send(app, Cmd::Refresh { host: host.to_owned() });
    }
}

fn status_changed(app: &App, clicks: &Clicks, host: &str, push: &ControlPush) {
    let s = app.s;
    let ControlPush::StatusChanged { session, title, status, .. } = push else { return };
    with_host(s, host, |h| {
        if let Some(x) = h.projects.iter_mut().flat_map(|p| p.sessions.iter_mut()).find(|x| x.id == *session) {
            x.title.clone_from(title);
            x.status = *status;
        }
    });
    let mut prev = None;
    s.statuses.update(|m| prev = m.insert((host.to_owned(), session.0.clone()), *status));
    tracing::debug!(%host, session = %session.0, ?prev, ?status, "session status changed");
    let visible = s.open.with_untracked(|o| o.as_ref().filter(|(h, _)| h == host).map(|(_, id)| id.clone()));
    let Some(note) = prev.and_then(|p| notify_rules::decide(p, push, visible.as_ref(), gui::interact::window_active()))
    else {
        return;
    };
    let (clicks, host, session) = (clicks.clone(), host.to_owned(), note.session.clone());
    let posted = crate::notify::post(&note, move || {
        // The window closed: nothing to open.
        let _ = clicks.send((host, session));
    });
    if let Err(e) = posted {
        s.notice.set(Some(e));
    }
}

/// Asks for the images of user messages among `events` that are not loaded or loading.
fn fetch_images(app: &App, host: &str, events: &[SessionEvent]) {
    for ev in events {
        let EventKind::UserPrompt { images, .. } = &ev.kind else { continue };
        for id in images {
            let mut wanted = false;
            app.s.images.update(|m| {
                if !m.contains_key(&id.0) {
                    m.insert(id.0.clone(), Shot::Loading);
                    wanted = true;
                }
            });
            if wanted {
                send(app, Cmd::GetImage { host: host.to_owned(), session: ev.session.clone(), image: id.clone() });
            }
        }
    }
}

fn with_host(s: State, host: &str, f: impl FnOnce(&mut HostView)) {
    s.hosts.update(|hs| {
        if let Some(h) = hs.iter_mut().find(|h| h.name == host) {
            f(h);
        }
    });
}

fn is_open(s: State, host: &str, session: &SessionId) -> bool {
    s.open.with_untracked(|o| o.as_ref().is_some_and(|(h, id)| h == host && id == session))
}

fn send(app: &App, cmd: Cmd) {
    if app.net.send(cmd).is_err() {
        app.s.notice.set(Some("The network thread has stopped; restart cove.".to_owned()));
    }
}

/// Sends a request about the open session, built from its id.
fn send_open(app: &App, req: impl FnOnce(SessionId) -> Request) {
    if let Some((host, session)) = app.s.open.get_untracked() {
        send(app, Cmd::Send { host, req: req(session) });
    }
}

fn save_remembered(app: &App) {
    let saved = app.s.remembered.with_untracked(|r| r.save(&app.remembered_path));
    if let Err(e) = saved {
        app.s.notice.set(Some(format!("Could not save {}: {e}", app.remembered_path.display())));
    }
}

fn open_session(app: &App, host: String, session: SessionId) {
    let s = app.s;
    if is_open(s, &host, &session) {
        return;
    }
    gui::batch(|| {
        s.transcript.update(|t| *t = Transcript::default());
        s.older_done.set(false);
        s.loading_older.set(false);
        s.notice.set(None);
        s.mode.set("default".to_owned());
        s.attached.set(Vec::new());
        s.attach_error.set(None);
        s.open.set(Some((host.clone(), session.clone())));
    });
    s.remembered.update(|r| r.last_session = Some((host.clone(), session.clone())));
    save_remembered(app);
    send(app, Cmd::Open { host, session });
}

fn add_host(app: &App) {
    let s = app.s;
    let name = s.new_host.get_untracked().trim().to_owned();
    let mut added = false;
    s.remembered.update(|r| added = r.add_host(&name));
    if !added {
        return;
    }
    save_remembered(app);
    s.hosts.update(|hs| hs.push(HostView { name: name.clone(), up: false, projects: vec![] }));
    s.new_host.set(String::new());
    send(app, Cmd::AddHost(name));
}

fn load_older(app: &App) {
    let s = app.s;
    if s.loading_older.get_untracked() || s.older_done.get_untracked() {
        return;
    }
    let Some(before_seq) = s.transcript.with_untracked(Transcript::first_seq).filter(|f| *f > 1) else {
        return;
    };
    let Some((host, session)) = s.open.get_untracked() else { return };
    s.loading_older.set(true);
    send(app, Cmd::LoadBefore { host, session, before_seq });
}

fn open_url(app: &App, url: &str) {
    if let Err(e) = std::process::Command::new("open").arg(url).spawn() {
        app.s.notice.set(Some(format!("Could not open {url}: {e}")));
    }
}

fn find_session(hosts: &[HostView], host: &str, id: &SessionId) -> Option<(SessionInfo, Project)> {
    hosts.iter().filter(|h| h.name == host).flat_map(|h| h.projects.iter()).find_map(|p| {
        p.sessions.iter().find(|x| x.id == *id).map(|x| (x.clone(), p.project.clone()))
    })
}

// ── views ────────────────────────────────────────────────────────────────────

fn column(gap: f32) -> Div {
    div().display(Display::Flex).flex_direction(FlexDirection::Column).gap(gap)
}

fn row(gap: f32) -> Div {
    div().display(Display::Flex).flex_direction(FlexDirection::Row).align_items(Align::Center).gap(gap)
}

fn mono(s: impl Into<String>) -> Div {
    div().font_family(FontFamily::GEIST_MONO).text_size(12.0).line_height(18.0).child(text(s.into()))
}

fn status_color(status: SessionStatus) -> Color {
    let t = theme();
    match status {
        SessionStatus::Idle => t.muted_foreground,
        SessionStatus::Running => Color::hex(BLUE),
        SessionStatus::WaitingForUser => Color::hex(AMBER),
        SessionStatus::Stopped => t.destructive,
    }
}

fn root(app: App) -> Element {
    let t = theme();
    let sign_in = app.s.sign_in;
    div()
        .size(pct(100.0))
        .display(Display::Flex)
        .background(t.background)
        .text_color(t.foreground)
        .text_size(14.0)
        .child(dynamic_view(
            move || matches!(sign_in.get(), SignIn::Local | SignIn::Authorized(_)),
            move |ready| if *ready { workspace(app.clone()) } else { sign_in_screen(app.clone()) },
        ))
        .into_element()
}

fn sign_in_screen(app: App) -> Element {
    let t = theme();
    let state = app.s.sign_in;
    div()
        .size(pct(100.0))
        .display(Display::Flex)
        .align_items(Align::Center)
        .justify_content(Justify::Center)
        .child(
            column(12.0)
                .width(440.0)
                .padding(24.0)
                .border(1.0)
                .border_color(t.border)
                .radius(12.0)
                .child(text("cove").text_size(20.0).font_weight(600))
                .child(
                    text_bound(move || match state.get() {
                        SignIn::Starting(n) if n.is_empty() => "Starting…".to_owned(),
                        SignIn::Starting(n) => format!("Starting this Mac's Tailscale node {n}…"),
                        SignIn::NeedsLogin { node, .. } => format!(
                            "{node} is not signed in to your tailnet. Open the sign-in page and sign in; cove continues by itself."
                        ),
                        SignIn::Failed(e) => format!("Tailscale: {e}"),
                        SignIn::Authorized(_) | SignIn::Local => "Signed in.".to_owned(),
                    })
                    .text_color(t.muted_foreground),
                )
                .child(show(
                    move || matches!(state.get(), SignIn::NeedsLogin { .. }),
                    move || {
                        let app = app.clone();
                        button(ButtonVariant::Default, ButtonSize::Default).child("Open sign-in page").on_click(move |_| {
                            if let SignIn::NeedsLogin { url, .. } = state.get_untracked() {
                                open_url(&app, &url);
                            }
                        })
                    },
                )),
        )
        .into_element()
}

fn workspace(app: App) -> Element {
    let open = app.s.open;
    let main = app.clone();
    div()
        .size(pct(100.0))
        .display(Display::Flex)
        .child(sidebar(app))
        .child(
            column(0.0).flex_grow(1.0).min_width(0.0).height(pct(100.0)).child(dynamic_view(
                move || open.get(),
                move |o| match o {
                    Some((host, id)) => conversation(main.clone(), host.clone(), id.clone()),
                    None => empty_main(),
                },
            )),
        )
        .into_element()
}

fn empty_main() -> Element {
    let t = theme();
    div()
        .size(pct(100.0))
        .display(Display::Flex)
        .align_items(Align::Center)
        .justify_content(Justify::Center)
        .text_color(t.muted_foreground)
        .child(text("Open a session, or start one with “+ session” on a project."))
        .into_element()
}

// ── sidebar ──────────────────────────────────────────────────────────────────

fn sidebar(app: App) -> Element {
    let t = theme();
    let s = app.s;
    let list = app.clone();
    column(0.0)
        .width(290.0)
        .flex_shrink(0.0)
        .height(pct(100.0))
        .background(t.sidebar)
        .border_right(1.0)
        .border_color(t.border)
        .child(
            column(2.0)
                .flex_grow(1.0)
                .min_height(0.0)
                .overflow_y(Overflow::Scroll)
                .padding(10.0)
                .child(dynamic_view(move || s.hosts.get(), move |hosts| host_list(&list, hosts))),
        )
        .child(project_form(app.clone()))
        .child(host_form(app.clone()))
        .child(
            text_bound(move || match s.sign_in.get() {
                SignIn::Local => "● local host (COVE_HOST_SOCKET)".to_owned(),
                SignIn::Authorized(n) => format!("● signed in as {n}"),
                _ => "○ not signed in".to_owned(),
            })
            .text_size(12.0)
            .text_color(Color::hex(GREEN))
            .padding(10.0),
        )
        .into_element()
}

fn host_list(app: &App, hosts: &[HostView]) -> Element {
    let t = theme();
    let mut list = column(2.0);
    if hosts.is_empty() {
        list = list.child(text("No hosts yet: add one below.").text_color(t.muted_foreground).text_size(13.0));
    }
    for h in hosts {
        let (mark, color) = if h.up { ("● connected", Color::hex(GREEN)) } else { ("○ connecting…", t.muted_foreground) };
        list = list.child(
            row(8.0)
                .padding_y(4.0)
                .child(text(h.name.clone()).font_weight(600).flex_grow(1.0).min_width(0.0).truncate(true))
                .child(text(mark).text_size(11.0).text_color(color).flex_shrink(0.0)),
        );
        for p in &h.projects {
            list = list.child(project_row(app, &h.name, p));
            list = list.child(delete_confirm(app, (h.name.clone(), p.project.id.clone()), p.project.name.clone()));
            for x in &p.sessions {
                list = list.child(session_row(app, &h.name, x));
            }
        }
        let (s, name) = (app.s, h.name.clone());
        list = list.child(
            div().padding_left(12.0).child(button(ButtonVariant::Ghost, ButtonSize::Xs).child("+ project").on_click(move |_| {
                gui::batch(|| {
                    s.pf_error.set(None);
                    s.form_host.set(Some(name.clone()));
                });
            })),
        );
    }
    list.into_element()
}

fn project_row(app: &App, host: &str, p: &ProjectView) -> Div {
    let t = theme();
    let (a, s, host, project) = (app.clone(), app.s, host.to_owned(), p.project.id.clone());
    let key = (host.clone(), project.clone());
    row(6.0)
        .padding_left(12.0)
        .padding_top(6.0)
        .child(
            column(0.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .child(text(p.project.name.clone()).font_weight(500).truncate(true))
                .child(text(p.project.path.clone()).text_size(11.0).text_color(t.muted_foreground).truncate(true)),
        )
        .when(p.project.missing, |r| r.child(badge(BadgeVariant::Destructive).child("⚠ folder missing")))
        .child(button(ButtonVariant::Ghost, ButtonSize::Xs).child("+ session").on_click(move |_| {
            send(&a, Cmd::CreateSession { host: host.clone(), project: project.clone() });
        }))
        .child(
            dropdown_menu()
                .child(dropdown_menu_trigger(button(ButtonVariant::Ghost, ButtonSize::Xs).child("⋯")))
                .child(
                    dropdown_menu_content().child(
                        dropdown_menu_item("Delete project", MenuItem::default().variant(MenuItemVariant::Destructive))
                            .on_select(move |_| s.deleting.set(Some(key.clone())))
                            .child("Delete project…"),
                    ),
                ),
        )
}

/// Asks before deleting the project `key` names: its sessions and their history go with it.
fn delete_confirm(app: &App, key: (String, ProjectId), name: String) -> Element {
    let t = theme();
    let s = app.s;
    let a = app.clone();
    let shown = key.clone();
    show(
        move || s.deleting.with(|d| d.as_ref() == Some(&shown)),
        move || {
            let (a, key) = (a.clone(), key.clone());
            column(6.0)
                .padding_left(26.0)
                .padding_y(4.0)
                .child(text(format!("Delete “{name}” with its sessions and their history?")).text_size(12.0).text_color(t.destructive))
                .child(
                    row(6.0)
                        .child(button(ButtonVariant::Destructive, ButtonSize::Xs).child("Delete").on_click(move |_| {
                            s.deleting.set(None);
                            send(&a, Cmd::DeleteProject { host: key.0.clone(), project: key.1.clone() });
                        }))
                        .child(button(ButtonVariant::Ghost, ButtonSize::Xs).child("Cancel").on_click(move |_| s.deleting.set(None))),
                )
        },
    )
    .into_element()
}

fn session_row(app: &App, host: &str, x: &SessionInfo) -> Div {
    let t = theme();
    let (glyph, word) = present::status_mark(x.status);
    let open = app.s.open;
    let key = (host.to_owned(), x.id.clone());
    let selected = key.clone();
    let a = app.clone();
    row(8.0)
        .padding_left(26.0)
        .padding_right(8.0)
        .padding_y(4.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .background(move || {
            let on = open.with(|o| o.as_ref() == Some(&selected));
            on.then(|| theme().sidebar_accent)
        })
        .on_click(move |_| open_session(&a, key.0.clone(), key.1.clone()))
        .child(text(glyph).text_color(status_color(x.status)).text_size(12.0))
        .child(text(if x.title.is_empty() { "New session".to_owned() } else { x.title.clone() }).flex_grow(1.0).min_width(0.0).truncate(true))
        .child(text(word).text_size(11.0).text_color(t.muted_foreground).flex_shrink(0.0))
}

fn project_form(app: App) -> Element {
    let s = app.s;
    show(
        move || s.form_host.get().is_some(),
        move || {
            let t = theme();
            let a = app.clone();
            column(8.0)
                .padding(10.0)
                .border_top(1.0)
                .border_color(t.border)
                .child(
                    text_bound(move || format!("New project on {}", s.form_host.get().unwrap_or_default()))
                        .font_weight(600),
                )
                .child(input().model(s.pf_name).placeholder("Name"))
                .child(
                    row(6.0)
                        .child(div().flex_grow(1.0).min_width(0.0).child(input().model(s.pf_path).placeholder("Absolute path on the host")))
                        .child({
                            let b = app.clone();
                            button(ButtonVariant::Outline, ButtonSize::Sm).child("Browse…").on_click(move |_| browse(&b, None))
                        }),
                )
                .child(folder_picker(app.clone()))
                .child(row(8.0).child(checkbox().model(s.pf_create)).child(text("Create the folder if missing").text_size(13.0)))
                .child(show(
                    move || s.pf_error.get().is_some(),
                    move || text_bound(move || s.pf_error.get().unwrap_or_default()).text_color(theme().destructive).text_size(12.0),
                ))
                .child(
                    row(8.0)
                        .child(button(ButtonVariant::Default, ButtonSize::Sm).child("Create").on_click(move |_| {
                            let Some(host) = s.form_host.get_untracked() else { return };
                            send(&a, Cmd::CreateProject {
                                host,
                                name: s.pf_name.get_untracked().trim().to_owned(),
                                path: s.pf_path.get_untracked().trim().to_owned(),
                                create_dir: s.pf_create.get_untracked(),
                            });
                        }))
                        .child(button(ButtonVariant::Ghost, ButtonSize::Sm).child("Cancel").on_click(move |_| {
                            gui::batch(|| {
                                s.form_host.set(None);
                                s.pf_browse.set(None);
                            });
                        })),
                )
        },
    )
    .into_element()
}

/// Lists a folder of the form's host in the picker: `None` for its home and the recent folders.
fn browse(app: &App, path: Option<String>) {
    if let Some(host) = app.s.form_host.get_untracked() {
        send(app, Cmd::ListFolders { host, path });
    }
}

/// Fills the form with `path`, naming the project after its last folder when it has no name yet.
fn use_folder(s: State, path: &str) {
    gui::batch(|| {
        if s.pf_name.get_untracked().trim().is_empty() {
            s.pf_name.set(present::folder_name(path));
        }
        s.pf_path.set(path.to_owned());
        s.pf_browse.set(None);
    });
}

/// The host's folders: recent ones, then the current folder with its parent and sub-folders.
fn folder_picker(app: App) -> Element {
    let s = app.s;
    dynamic_view(move || s.pf_browse.get(), move |listing: &Option<Result<Folders, String>>| {
        let t = theme();
        let Some(listing) = listing else { return Element::Empty };
        let close = button(ButtonVariant::Ghost, ButtonSize::Xs).child("Close").on_click(move |_| s.pf_browse.set(None));
        let mut c = column(6.0).padding(8.0).radius(6.0).border(1.0).border_color(t.border);
        let f = match listing {
            Ok(f) => f,
            Err(e) => {
                let home = app.clone();
                return c
                    .child(text(e.clone()).text_size(12.0).text_color(t.destructive))
                    .child(
                        row(6.0)
                            .child(button(ButtonVariant::Outline, ButtonSize::Xs).child("Home").on_click(move |_| browse(&home, None)))
                            .child(close),
                    )
                    .into_element();
            }
        };
        let pick = |path: String, label: String| {
            row(0.0)
                .padding_x(6.0)
                .padding_y(3.0)
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .child(mono(label).text_size(12.0).flex_grow(1.0).min_width(0.0).truncate(true))
                .on_click(move |_| use_folder(s, &path))
        };
        if !f.recent.is_empty() {
            c = c.child(text("Recent").text_size(11.0).font_weight(600).text_color(t.muted_foreground));
            for r in f.recent.iter().take(6) {
                c = c.child(pick(r.clone(), r.clone()));
            }
        }
        let up = app.clone();
        let parent = f.parent.clone();
        c = c.child(
            row(6.0)
                .padding_top(4.0)
                .child(
                    button(ButtonVariant::Outline, ButtonSize::Xs)
                        .child("Up")
                        .disabled(parent.is_none())
                        .on_click(move |_| browse(&up, parent.clone())),
                )
                .child(mono(f.path.clone()).text_size(12.0).flex_grow(1.0).min_width(0.0).truncate(true)),
        );
        let mut list = column(0.0);
        if f.folders.is_empty() {
            list = list.child(text("No sub-folders").text_size(12.0).text_color(t.muted_foreground).padding_x(6.0));
        }
        for name in &f.folders {
            let (a, path) = (app.clone(), present::child_path(&f.path, name));
            list = list.child(
                row(0.0)
                    .padding_x(6.0)
                    .padding_y(3.0)
                    .radius(4.0)
                    .cursor(Cursor::Pointer)
                        .child(text(format!("{name}/")).text_size(13.0).truncate(true))
                    .on_click(move |_| browse(&a, Some(path.clone()))),
            );
        }
        let chosen = f.path.clone();
        c.child(div().max_height(180.0).overflow_y(Overflow::Scroll).child(list))
            .child(
                row(6.0)
                    .child(
                        button(ButtonVariant::Default, ButtonSize::Xs)
                            .child("Use this folder")
                            .on_click(move |_| use_folder(s, &chosen)),
                    )
                    .child(close),
            )
            .into_element()
    })
    .into_element()
}

fn host_form(app: App) -> Element {
    if app.local {
        return Element::Empty;
    }
    let t = theme();
    let s = app.s;
    row(6.0)
        .padding(10.0)
        .border_top(1.0)
        .border_color(t.border)
        .child(div().flex_grow(1.0).min_width(0.0).child(input().model(s.new_host).placeholder("cove-host-<machine>")))
        .child(button(ButtonVariant::Outline, ButtonSize::Sm).child("+ host").on_click(move |_| add_host(&app)))
        .into_element()
}

// ── conversation ─────────────────────────────────────────────────────────────

/// What an item's view needs: the app, the open session's host, and which folds are open.
#[derive(Clone)]
struct Cx {
    app: App,
    host: String,
    expanded: Signal<BTreeSet<String>>,
}

fn conversation(app: App, host: String, id: SessionId) -> Element {
    let t = theme();
    let s = app.s;
    let cx = Cx { app: app.clone(), host: host.clone(), expanded: Signal::new(BTreeSet::new()) };
    let scroll = ScrollHandle::new();
    // Offset and range at the last layout: follow new output while the reader is at the bottom, and load
    // earlier turns when they scroll up to the top.
    let last = Rc::new(Cell::new((0.0_f32, 0.0_f32)));
    let hook = app.clone();
    scroll.on_layout(move |l| {
        let (prev_off, prev_max) = last.get();
        let (off, max) = (l.offset.1, l.max.1);
        last.set((off, max));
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
    let items_cx = cx.clone();
    column(0.0)
        .size(pct(100.0))
        .child(header(&app, &host, &id))
        .child(show(
            move || s.notice.get().is_some(),
            move || {
                row(8.0)
                    .padding_x(20.0)
                    .padding_y(6.0)
                    .background(Color::hex(0xfef2f2))
                    .child(text_bound(move || s.notice.get().unwrap_or_default()).text_color(theme().destructive).flex_grow(1.0))
                    .child(button(ButtonVariant::Ghost, ButtonSize::Xs).child("Dismiss").on_click(move |_| s.notice.set(None)))
            },
        ))
        .child(
            div().flex_grow(1.0).min_height(0.0).overflow_y(Overflow::Scroll).track_scroll(&scroll).child(
                column(14.0)
                    .padding_x(28.0)
                    .padding_y(18.0)
                    .child(show(
                        move || {
                            !s.older_done.get() && s.transcript.with(|t| t.first_seq().is_some_and(|f| f > 1))
                        },
                        move || {
                            let a = more.clone();
                            row(8.0).justify_content(Justify::Center).child(
                                button(ButtonVariant::Ghost, ButtonSize::Sm)
                                    .child(text_bound(move || {
                                        if s.loading_older.get() { "Loading…" } else { "Load earlier" }.to_owned()
                                    }))
                                    .on_click(move |_| load_older(&a)),
                            )
                        },
                    ))
                    .child(show(
                        move || s.transcript.with(|t| t.items().is_empty()),
                        move || text("No messages yet.").text_color(theme().muted_foreground),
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
            ),
        )
        .child(composer(app.clone()))
        .background(t.background)
        .into_element()
}

fn header(app: &App, host: &str, id: &SessionId) -> Div {
    let t = theme();
    let s = app.s;
    let (h1, id1, h2, id2) = (host.to_owned(), id.clone(), host.to_owned(), id.clone());
    let status = move || s.transcript.with(|t| t.header().status).or_else(|| find_session(&s.hosts.get(), &h2, &id2).map(|(x, _)| x.status));
    let status2 = status.clone();
    let (mode_app, stop_app) = (app.clone(), app.clone());
    let rate_host = host.to_owned();
    column(6.0)
        .padding_x(20.0)
        .padding_y(10.0)
        .border_bottom(1.0)
        .border_color(t.border)
        .child(
            row(10.0)
                .child(
                    column(2.0)
                        .flex_grow(1.0)
                        .min_width(0.0)
                        .child(
                            text_bound(move || {
                                find_session(&s.hosts.get(), &h1, &id1)
                                    .map(|(x, _)| x.title)
                                    .filter(|t| !t.is_empty())
                                    .unwrap_or_else(|| "New session".to_owned())
                            })
                            .font_weight(600)
                            .text_size(15.0)
                            .truncate(true),
                        )
                        .child({
                            let (h, id) = (host.to_owned(), id.clone());
                            text_bound(move || {
                                let path = find_session(&s.hosts.get(), &h, &id).map(|(_, p)| p.path).unwrap_or_default();
                                format!("{h} · {path}")
                            })
                            .text_size(12.0)
                            .text_color(t.muted_foreground)
                            .truncate(true)
                        }),
                )
                .child(
                    text_bound(move || {
                        status().map(|st| {
                            let (g, w) = present::status_mark(st);
                            format!("{g} {w}")
                        })
                        .unwrap_or_default()
                    })
                    .text_size(12.0)
                    .text_color(move || status2().map_or(theme().muted_foreground, status_color)),
                )
                .child(
                    native_select(present::MODES.iter().map(|(_, v, label)| native_select_option(v, label)).collect::<Vec<_>>())
                        .model(s.mode)
                        .on_change(move |v: String| {
                            if let Some(mode) = present::mode_of(&v) {
                                send_open(&mode_app, |session| Request::SetPermissionMode { session, mode });
                            }
                        }),
                )
                .child(
                    button(ButtonVariant::Outline, ButtonSize::Sm)
                        .child("■ Stop")
                        .on_click(move |_| send_open(&stop_app, |session| Request::Interrupt { session })),
                ),
        )
        .child(show(
            move || s.transcript.with(|t| !t.header().running_tasks.is_empty()),
            move || {
                text_bound(move || {
                    s.transcript.with(|t| {
                        let tasks = &t.header().running_tasks;
                        let names: Vec<&str> = tasks.iter().map(|x| x.description.as_str()).collect();
                        format!("● {} background task{} running: {}", tasks.len(), if tasks.len() == 1 { "" } else { "s" }, names.join(", "))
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
                    s.transcript.with(|t| format!("⚠ Rate limited until {}", t.header().rate_limit_until.clone().unwrap_or_default()))
                })
                .text_size(12.0)
                .text_color(Color::hex(AMBER))
            },
        ))
        .child(show(
            move || s.transcript.with(|t| t.header().last_error.is_some()),
            move || {
                let h = rate_host.clone();
                text_bound(move || {
                    s.transcript.with(|t| match &t.header().last_error {
                        Some((kind, msg)) => match present::error_action(*kind, &h) {
                            Some(action) => format!("⚠ {action}"),
                            None => format!("⚠ {}", present::cut(msg, 160)),
                        },
                        None => String::new(),
                    })
                })
                .text_size(12.0)
                .text_color(theme().destructive)
            },
        ))
}

/// ⌘V.
fn is_paste(e: &KeyEvent) -> bool {
    e.modifiers.command && !e.modifiers.shift && matches!(&e.key, Key::Character(c) if c.eq_ignore_ascii_case("v"))
}

/// Attaches the clipboard's image, if it holds one; `true` when it did (the paste is then taken).
fn paste_image(app: &App) -> bool {
    match attach_images::clipboard_png() {
        Ok(Some(png)) => {
            add_image(app, &png);
            true
        }
        Ok(None) => false,
        Err(e) => {
            app.s.attach_error.set(Some(e));
            false
        }
    }
}

/// Adds image `bytes` to the composer, or says why not.
fn add_image(app: &App, bytes: &[u8]) {
    let s = app.s;
    let id = app.next_image.get();
    app.next_image.set(id.wrapping_add(1));
    match attach_images::attach(bytes, s.attached.with_untracked(Vec::len), id) {
        Ok(a) => gui::batch(|| {
            s.attached.update(|v| v.push(a));
            s.attach_error.set(None);
        }),
        Err(e) => s.attach_error.set(Some(e)),
    }
}

/// `img` in a box `height` pixels high, its width keeping the aspect.
fn picture(img: &ImageSource, height: f32) -> Div {
    let (w, h) = img.size();
    let width = if h == 0 { height } else { height * f32::from(u16::try_from(w).unwrap_or(u16::MAX)) / f32::from(u16::try_from(h).unwrap_or(u16::MAX)) };
    div().width(width).height(height).radius(6.0).overflow(Overflow::Hidden).child(image(img.clone()).width(width).height(height))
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
                        .child(button(ButtonVariant::Ghost, ButtonSize::Xs).child("×").on_click(move |_| {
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
    column(6.0)
        .padding_x(20.0)
        .padding_y(12.0)
        .child(show(
            move || s.attach_error.get().is_some(),
            move || {
                row(8.0)
                    .child(text_bound(move || s.attach_error.get().unwrap_or_default()).text_size(12.0).text_color(theme().destructive).flex_grow(1.0))
                    .child(button(ButtonVariant::Ghost, ButtonSize::Xs).child("Dismiss").on_click(move |_| s.attach_error.set(None)))
            },
        ))
        .child(show(
            move || s.undelivered.with(|u| u.as_ref().is_some_and(|u| s.open.with(|o| o.as_ref() == Some(&(u.host.clone(), u.session.clone()))))),
            move || undelivered_row(&retry),
        ))
        .child(
            prompt_input(
                PromptInputProps::default()
                    // Prompts sent during a running turn queue on the host, so the composer always sends; Stop is
                    // in the header.
                    .status(SendStatus::Idle)
                    .placeholder("Message Claude… (Enter sends, Shift+Enter is a new line)".to_owned())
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
                            s.attach_error.set(None);
                        });
                    })
                    .on_stop(move || send_open(&stop, |session| Request::Interrupt { session })),
            )
            .model(s.composer)
            .attachments(move || !s.attached.with(Vec::is_empty), move || attachment_tray(s))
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
        let error = format!("{} is not connected", p.host);
        s.undelivered.set(Some(Undelivered { error, ..p }));
    }
}

/// The prompt that did not reach its host: its text, why, and a retry that sends it again as it was.
fn undelivered_row(app: &App) -> Div {
    let t = theme();
    let s = app.s;
    let a = app.clone();
    row(8.0)
        .padding(8.0)
        .radius(8.0)
        .border(1.0)
        .border_color(t.destructive)
        .child(
            column(2.0)
                .flex_grow(1.0)
                .min_width(0.0)
                .child(
                    text_bound(move || s.undelivered.with(|u| u.as_ref().map(|u| format!("Not delivered: {}", u.error)).unwrap_or_default()))
                        .text_size(12.0)
                        .text_color(t.destructive),
                )
                .child(text_bound(move || s.undelivered.with(|u| u.as_ref().map(|u| u.text.clone()).unwrap_or_default())).truncate(true)),
        )
        .child(button(ButtonVariant::Outline, ButtonSize::Xs).child("Retry").on_click(move |_| {
            if let Some(u) = s.undelivered.get_untracked() {
                send_prompt(&a, u);
            }
        }))
        .child(button(ButtonVariant::Ghost, ButtonSize::Xs).child("Dismiss").on_click(move |_| s.undelivered.set(None)))
}

// ── items ────────────────────────────────────────────────────────────────────

/// One transcript item; `key` names it among its siblings (for the open/closed state of folds).
fn item_view(cx: &Cx, key: &str, item: &Item) -> Element {
    let t = theme();
    match item {
        Item::User { text: body, images } => row(0.0)
            .justify_content(Justify::End)
            .child(
                column(4.0)
                    .max_width(pct(80.0))
                    .padding_x(14.0)
                    .padding_y(9.0)
                    .radius(12.0)
                    .background(t.muted)
                    .child(text(body.clone()))
                    .when(!images.is_empty(), |c| c.child(sent_images(cx.app.s, images))),
            )
            .into_element(),
        Item::Assistant { markdown: md } => div().child(markdown(MarkdownProps::default().text(md.clone()))).into_element(),
        Item::Thinking { text: body } => {
            let body = body.clone();
            fold(cx, &format!("thinking/{key}"), text("Thinking").italic(true).text_color(t.muted_foreground), move || {
                div().padding_left(16.0).child(text(body.clone()).text_size(13.0).italic(true).text_color(theme().muted_foreground))
            })
        }
        Item::Tool { id, name, input, body, result, children } => tool_card(cx, id, name, input, body, result.as_ref(), children),
        Item::Pending { request_id, card } => pending_card(cx, request_id, card),
        Item::Cost { usd } => row(0.0)
            .justify_content(Justify::End)
            .child(text(format!("${usd:.4}")).text_size(11.0).text_color(t.muted_foreground))
            .into_element(),
        Item::Error { kind, message } => column(4.0)
            .padding(12.0)
            .radius(8.0)
            .border(1.0)
            .border_color(t.destructive)
            .child(text(message.clone()).text_color(t.destructive))
            .when_some(present::error_action(*kind, &cx.host), |c, action| c.child(text(action).font_weight(500)))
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
        r = r.child(dynamic_view(move || s.images.with(|m| m.get(&key).cloned()), |shot: &Option<Shot>| {
            let t = theme();
            match shot {
                Some(Shot::Ready(img)) => picture(img, 120.0).into_element(),
                Some(Shot::Failed(e)) => text(format!("image unavailable: {e}")).text_size(12.0).text_color(t.destructive).into_element(),
                Some(Shot::Loading) | None => text("loading image…").text_size(12.0).text_color(t.muted_foreground).into_element(),
            }
        }));
    }
    r
}

/// A clickable title that shows `body` while open; open state is kept by `key` across re-renders.
fn fold<E: IntoElement>(cx: &Cx, key: &str, title: impl IntoElement, body: impl Fn() -> E + 'static) -> Element {
    let expanded = cx.expanded;
    let (k1, k2, k3) = (key.to_owned(), key.to_owned(), key.to_owned());
    column(6.0)
        .child(
            row(6.0)
                .cursor(Cursor::Pointer)
                .on_click(move |_| {
                    expanded.update(|o| {
                        if !o.remove(&k1) {
                            o.insert(k1.clone());
                        }
                    });
                })
                .child(
                    text_bound(move || if expanded.with(|o| o.contains(&k2)) { "⌄" } else { "›" }.to_owned())
                        .text_color(theme().muted_foreground),
                )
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
    let (mark, color) = match result {
        None => ("…", t.muted_foreground),
        Some(r) if r.is_error => ("✗", t.destructive),
        Some(_) => ("✓", Color::hex(GREEN)),
    };
    let title = row(8.0)
        .flex_grow(1.0)
        .min_width(0.0)
        .child(text(name.to_owned()).font_weight(600).font_family(FontFamily::GEIST_MONO).text_size(13.0))
        .child(text(present::tool_summary(name, input)).text_color(t.muted_foreground).text_size(13.0).truncate(true).flex_grow(1.0).min_width(0.0))
        .when(!children.is_empty(), |r| r.child(text(format!("{} steps", children.len())).text_size(11.0).text_color(t.muted_foreground)))
        .child(text(mark).text_color(color));
    let (inner, body, result, children) = (cx.clone(), body.clone(), result.cloned(), children.to_vec());
    let key = format!("tool/{id}");
    let fold_key = key.clone();
    column(0.0)
        .padding_x(12.0)
        .padding_y(8.0)
        .radius(8.0)
        .border(1.0)
        .border_color(t.border)
        .child(fold(cx, &fold_key, title, move || tool_body(&inner, &key, &body, result.as_ref(), &children)))
        .into_element()
}

fn tool_body(cx: &Cx, key: &str, body: &ToolBody, result: Option<&ToolResult>, children: &[Item]) -> Div {
    let t = theme();
    let mut col = column(8.0).padding_top(4.0);
    col = match body {
        ToolBody::Diff(d) => col.child(diff_view(d)),
        ToolBody::NewFile { path, text: content } => col.child(
            column(0.0)
                .child(text(format!("new file {path}")).font_weight(600).font_family(FontFamily::GEIST_MONO).text_size(12.0))
                .children(content.lines().take(MAX_LINES).map(|l| line_view('+', l, Some(Color::hex(0xdcfce7))))),
        ),
        ToolBody::Raw(v) => col.child(
            mono(present::cut(&serde_json::to_string_pretty(v).unwrap_or_default(), MAX_TOOL_TEXT))
                .padding(8.0)
                .radius(6.0)
                .background(t.muted),
        ),
    };
    if let Some(r) = result {
        let shown = present::cut(&present::result_text(&r.content), MAX_TOOL_TEXT);
        col = col.child(
            column(2.0)
                .child(text(if r.is_error { "Error" } else { "Result" }).text_size(11.0).text_color(t.muted_foreground))
                .child(mono(shown).text_color(if r.is_error { t.destructive } else { t.foreground })),
        );
    }
    if !children.is_empty() {
        let nested = children.iter().enumerate().map(|(i, c)| item_view(cx, &format!("{key}/{i}"), c));
        col = col.child(column(10.0).padding_left(12.0).border_left(2.0).border_color(t.border).children(nested));
    }
    col
}

fn diff_view(d: &FileDiff) -> Div {
    let t = theme();
    let mut col = column(0.0).child(text(d.path.clone()).font_weight(600).font_family(FontFamily::GEIST_MONO).text_size(12.0));
    let mut budget = MAX_LINES;
    for h in &d.hunks {
        col = col.child(mono(h.header.clone()).text_color(t.muted_foreground));
        for l in h.lines.iter().take(budget) {
            col = col.child(match l {
                Line::Context(s) => line_view(' ', s, None),
                Line::Added(s) => line_view('+', s, Some(Color::hex(0xdcfce7))),
                Line::Removed(s) => line_view('-', s, Some(Color::hex(0xfee2e2))),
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

fn card_box() -> Div {
    let t = theme();
    column(10.0).padding(14.0).radius(10.0).border(1.0).border_color(Color::hex(AMBER)).background(t.card)
}

fn answer(cx: &Cx, req: impl FnOnce(SessionId) -> Request) {
    send_open(&cx.app, req);
}

fn pending_card(cx: &Cx, request_id: &RequestId, card: &PendingCard) -> Element {
    let t = theme();
    match card {
        PendingCard::Permission { tool_name, input, decision_reason, can_always } => {
            let decide = |label: &'static str, variant: ButtonVariant, decision: PermissionDecision| {
                let (cx, rid) = (cx.clone(), request_id.clone());
                button(variant, ButtonSize::Sm).child(label).on_click(move |_| {
                    let (rid, decision) = (rid.clone(), decision.clone());
                    answer(&cx, |session| Request::AnswerPermission { session, request_id: rid, decision });
                })
            };
            card_box()
                .child(text(format!("Allow {tool_name}?")).font_weight(600))
                .child(mono(present::tool_summary(tool_name, input)).text_color(t.muted_foreground))
                .when_some(decision_reason.clone(), |c, why| c.child(text(why).text_size(13.0).text_color(t.muted_foreground)))
                .child(
                    row(8.0)
                        .child(decide("Allow", ButtonVariant::Default, PermissionDecision::Allow))
                        .when(*can_always, |r| r.child(decide("Always", ButtonVariant::Secondary, PermissionDecision::AllowAlways)))
                        .child(decide(
                            "Deny",
                            ButtonVariant::Outline,
                            PermissionDecision::Deny { message: "The user denied this in cove.".to_owned() },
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
            let (a, b, r1, r2) = (cx.clone(), cx.clone(), request_id.clone(), request_id.clone());
            card_box()
                .child(text("Plan ready for review").font_weight(600))
                .child(div().padding(10.0).radius(6.0).background(t.background).child(markdown(MarkdownProps::default().text(plan.clone()))))
                .child(
                    row(8.0)
                        .child(text("Then:").text_size(13.0))
                        .child(native_select(options).model(mode))
                        .child(button(ButtonVariant::Default, ButtonSize::Sm).child("Approve").on_click(move |_| {
                            let (rid, mode_after) = (r1.clone(), present::mode_of(&mode.get_untracked()));
                            answer(&a, |session| Request::AnswerPlan { session, request_id: rid, approve: true, mode_after });
                        }))
                        .child(button(ButtonVariant::Outline, ButtonSize::Sm).child("Keep planning").on_click(move |_| {
                            let rid = r2.clone();
                            answer(&b, |session| Request::AnswerPlan { session, request_id: rid, approve: false, mode_after: None });
                        })),
                )
                .into_element()
        }
        PendingCard::Elicitation { server, message, url } => {
            let reply = |label: &'static str, variant: ButtonVariant, action: ElicitationAction| {
                let (cx, rid) = (cx.clone(), request_id.clone());
                button(variant, ButtonSize::Sm).child(label).on_click(move |_| {
                    let (rid, action) = (rid.clone(), action.clone());
                    answer(&cx, |session| Request::AnswerElicitation { session, request_id: rid, action });
                })
            };
            let link = url.clone().map(|u| {
                let a = cx.app.clone();
                let target = u.clone();
                row(8.0)
                    .child(button(ButtonVariant::Secondary, ButtonSize::Sm).child("Open link").on_click(move |_| open_url(&a, &target)))
                    .child(text(u).text_size(12.0).text_color(t.muted_foreground).truncate(true))
            });
            card_box()
                .child(text(format!("{server} asks")).font_weight(600))
                .child(text(message.clone()))
                .when_some(link, |c, l| c.child(l))
                .child(
                    row(8.0)
                        .child(reply("Accept", ButtonVariant::Default, ElicitationAction::Accept { content: Value::Object(serde_json::Map::new()) }))
                        .child(reply("Decline", ButtonVariant::Outline, ElicitationAction::Decline)),
                )
                .into_element()
        }
    }
}

fn question_card(cx: &Cx, request_id: &RequestId, questions: &Value) -> Element {
    let t = theme();
    let qs = present::questions(questions);
    let picked: Signal<Vec<Picked>> = Signal::new(vec![Picked::default(); qs.len()]);
    let mut card = card_box().child(text("Claude has a question").font_weight(600));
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
                        button(move || if chosen() { ButtonVariant::Default } else { ButtonVariant::Outline }, ButtonSize::Sm)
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
                    .child(text(o.description.clone()).text_size(12.0).text_color(t.muted_foreground)),
            );
        }
        card = card.child(
            column(6.0)
                .when(!q.header.is_empty(), |c| c.child(row(0.0).child(badge(BadgeVariant::Secondary).child(q.header.clone()))))
                .child(text(q.question.clone()).font_weight(500))
                .child(text(if q.multi { "Choose any." } else { "Choose one." }).text_size(12.0).text_color(t.muted_foreground))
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
    card.child(button(ButtonVariant::Default, ButtonSize::Sm).child("Submit").on_click(move |_| {
        let answers = present::answers(&qs, &picked.get_untracked());
        let rid = rid.clone();
        answer(&a, |session| Request::AnswerQuestion { session, request_id: rid, answers });
    }))
    .into_element()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Drives the real window headless (no window, no focus taken), for development:
    /// `COVE_SCRIPT=<file> [COVE_HOST_SOCKET=…] cargo test -p cove headless -- --ignored --nocapture`. It follows the
    /// script file as lines are appended, drawing a frame every 300 ms meanwhile so network news shows. Each line is
    /// a devtools command (`click`, `find`, `screenshot PATH`…), `sleep MS` (real time, then a frame), or `quit`.
    #[test]
    #[ignore = "needs a running cove-host"]
    fn headless() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_writer(std::io::stderr)
            .try_init();
        let socket = std::env::var_os("COVE_HOST_SOCKET").map(PathBuf::from);
        let path = std::env::var("COVE_SCRIPT").unwrap();
        let mut scenario = gui::app::Scenario::measuring(setup(socket), 1280, 852, 1.0).unwrap();
        // COVE_WINDOW_INACTIVE: the window starts without the keyboard focus, as cove.app opened in the background.
        if std::env::var_os("COVE_WINDOW_INACTIVE").is_some() {
            scenario.set_window_active(false);
        }
        let mut session = gui::devtools::Session::new(scenario).unwrap();
        let mut done = 0;
        loop {
            let script = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = script.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            let Some(line) = lines.get(done).copied() else {
                std::thread::sleep(Duration::from_millis(300));
                let _ = session.run("frame");
                continue;
            };
            done += 1;
            if line == "quit" {
                return;
            }
            if let Some(ms) = line.strip_prefix("sleep ") {
                std::thread::sleep(Duration::from_millis(ms.parse().unwrap()));
                let _ = session.run("frame");
                continue;
            }
            let answer = session.run(line).unwrap_or_else(|e| format!("error: {e}"));
            println!("> {line}\n{}", answer.lines().take(12).collect::<Vec<_>>().join("\n"));
        }
    }
}
