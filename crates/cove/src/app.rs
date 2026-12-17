//! The window: the sidebar of hosts → projects → sessions, the page that shows the open session, and the
//! dialogs that add hosts and projects. State lives in signals; the network thread reports through a mailbox.
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use cove_proto::{
    ContextDetail, ControlPush, Effort, EventKind, HostModels, ImageInput, PermissionMode, Project,
    ProjectId, Request, SessionEvent, SessionId, SessionInfo, SessionLive, SessionProcesses,
    SessionStatus,
};
use gui::component::dynamic_view;
use gui::mailbox::Sender;
use gui::prelude::*;
use gui::{Color, Div, Element, ImageSource, Signal, div, text};
use shadcn::{Toast, ToastKind, theme, toast, toaster_at};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::attach_images::Attached;
use crate::hosts::{Channel, Remembered, state_dir};
use crate::net::{Cmd, Note, SignIn};
use crate::side_tabs::SideTabs;
use crate::view::Transcript;
use crate::{conversation, dialogs, notify_rules, settings, sidebar};

pub(crate) const GREEN: u32 = 0x22c55e;
pub(crate) const BLUE: u32 = 0x60a5fa;
pub(crate) const AMBER: u32 = 0xf59e0b;
pub(crate) const VIOLET: u32 = 0xa78bfa;
pub(crate) const RED: u32 = 0xf87171;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectView {
    pub(crate) project: Project,
    pub(crate) sessions: Vec<SessionInfo>,
    pub(crate) terminals: Vec<cove_proto::TerminalInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HostView {
    /// The host's key: its ID (a host older than host IDs: its route).
    pub(crate) name: String,
    /// What the host is called on screen.
    pub(crate) label: String,
    /// Reached on this Mac's socket.
    pub(crate) local: bool,
    pub(crate) up: bool,
    pub(crate) pool: String,
    pub(crate) platform: String,
    pub(crate) accounts: Vec<crate::account_pool::Seat>,
    pub(crate) projects: Vec<ProjectView>,
    /// The models the host offers; `None` until it says, or from a host older than model lists.
    pub(crate) models: Option<HostModels>,
    /// A model scan the user asked for is running.
    pub(crate) scanning: bool,
    /// The host's settings; `None` until it says, or from a host older than host settings.
    pub(crate) settings: Option<cove_proto::HostSettings>,
}

impl HostView {
    /// Host `name`, just reached.
    fn new(name: String, label: String, local: bool) -> HostView {
        HostView {
            name,
            label,
            local,
            up: true,
            pool: String::new(),
            platform: String::new(),
            accounts: vec![],
            projects: vec![],
            models: None,
            scanning: false,
            settings: None,
        }
    }
}

/// An image of a sent message, by its id.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Shot {
    Loading,
    Ready(ImageSource),
    Failed(String),
}

// The pixels compare by identity, which is an equivalence.
impl Eq for Shot {}

/// One folder's sub-folders as the New project picker knows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Listing {
    Loading,
    Ready(Vec<String>),
    Failed(String),
}

/// Where a notification click asks to go: a host and one of its sessions.
type Clicks = Sender<(String, SessionId)>;

/// Every signal of the window.
#[derive(Clone, Copy)]
pub(crate) struct State {
    pub(crate) remembered: Signal<Remembered>,
    pub(crate) sign_in: Signal<SignIn>,
    pub(crate) hosts: Signal<Vec<HostView>>,
    /// The open session and everything about showing it.
    pub(crate) pane: Pane,
    /// The side chat the side panel shows, beside its parent in `pane`.
    pub(crate) child: Pane,
    /// Folded sidebar sections: `h:<host>` and `p:<host>/<project id>`.
    pub(crate) folded: Signal<BTreeSet<String>>,
    /// Settings shows in the main area while this holds.
    pub(crate) settings_open: Signal<bool>,
    /// On a narrow screen (`narrow`), the session list covers the page while this holds.
    pub(crate) list_open: Signal<bool>,
    /// The host name typed in Settings' "Add host by name".
    /// Routes found but not reached yet, as (route, label) (`Note::Unreached`).
    pub(crate) unreached: Signal<Vec<(String, String)>>,
    /// The New project dialog: open, its host, its fields and the host's error.
    pub(crate) pf_open: Signal<bool>,
    pub(crate) form_host: Signal<Option<String>>,
    pub(crate) pf_name: Signal<String>,
    pub(crate) pf_path: Signal<String>,
    pub(crate) pf_error: Signal<Option<String>>,
    /// The folder picker: the host's home folder (`None` while asked), its recent folders, the folder its first
    /// column lists, and every folder listed so far by path.
    pub(crate) pf_home: Signal<Option<Result<String, String>>>,
    pub(crate) pf_recent: Signal<Vec<String>>,
    pub(crate) pf_root: Signal<String>,
    pub(crate) pf_listings: Signal<BTreeMap<String, Listing>>,
    /// The Open from Claude Code dialog: open, its host, what the host listed (`None` while asked), the search and
    /// state filter, whether a conversation is being opened, and the host's error.
    pub(crate) cc_open: Signal<bool>,
    pub(crate) cc_host: Signal<Option<String>>,
    pub(crate) cc_list: Signal<Option<crate::claude_code::Listing>>,
    pub(crate) cc_query: Signal<String>,
    pub(crate) cc_filter: Signal<Option<String>>,
    pub(crate) cc_opening: Signal<bool>,
    pub(crate) cc_error: Signal<Option<String>>,
    /// Images of sent messages, by id.
    pub(crate) images: Signal<BTreeMap<String, Shot>>,
    /// Text files replies cite, by host, session and path (see `file_view`).
    pub(crate) texts: Signal<BTreeMap<String, crate::file_view::Read>>,
    /// Each session's last known status by (host, session id), from every status push and, for sessions not
    /// yet in it, from session lists: the notification rules compare against it.
    pub(crate) statuses: Signal<BTreeMap<(String, String), SessionStatus>>,
    /// Sessions making a recap the owner asked for, by (host, session id).
    pub(crate) recapping: Signal<BTreeSet<(String, String)>>,
    /// The last prompt that did not reach its host, offered for a retry.
    pub(crate) undelivered: Signal<Option<Undelivered>>,
    /// Prompts on their way to their host, shown in their chat until the host shows them.
    pub(crate) sending: Signal<Vec<Sending>>,
    /// Requests whose host has not answered yet.
    pub(crate) waiting: Signal<Vec<Waiting>>,
    /// The project whose deletion waits for a confirmation: host, id, name.
    pub(crate) deleting: Signal<Option<(String, ProjectId, String)>>,
    /// The host whose restart waits for a confirmation.
    pub(crate) restarting: Signal<Option<String>>,
    /// Sessions being archived: shown sealed until their host answers.
    pub(crate) archiving: Signal<BTreeSet<(String, SessionId)>>,
    /// The session open when cove last ran: opened once its host lists it, forgotten if the host doesn't.
    pub(crate) reopen: Signal<Option<(String, SessionId)>>,
    /// Unix seconds, renewed every minute: the sidebar's session ages read it.
    pub(crate) now: Signal<i64>,
}

/// A prompt the host did not get, all of it, and why.
/// A file the user picked or pasted: its name and bytes.
pub(crate) type Picked = (String, Vec<u8>);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Undelivered {
    pub(crate) host: String,
    pub(crate) session: SessionId,
    pub(crate) text: String,
    pub(crate) images: Vec<ImageInput>,
    pub(crate) files: Vec<cove_proto::FileInput>,
    pub(crate) error: String,
}

/// A prompt on its way to its host.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sending {
    pub(crate) id: u64,
    /// The prompt, its `error` unused.
    pub(crate) prompt: Undelivered,
    /// When it was sent, in unix seconds.
    pub(crate) since: i64,
    /// The host has it: it stays until the host's transcript or queue shows it, or `SHOWN_WITHIN` passes.
    pub(crate) delivered: bool,
}

/// A request sent to a host that has not answered yet.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Waiting {
    pub(crate) id: u64,
    pub(crate) req: Request,
    /// The loading toast shown once it took longer than `LATE`.
    pub(crate) toast: Option<shadcn::ToastId>,
}

/// How long a request may wait for its host before a toast says it is still waiting.
const LATE: std::time::Duration = std::time::Duration::from_secs(1);
/// How long a delivered prompt stays on screen while its host's transcript or queue does not show it yet.
const SHOWN_WITHIN: std::time::Duration = std::time::Duration::from_secs(3);

/// The main area: the session it shows (none: the start page) and everything about showing it.
#[derive(Clone, Copy)]
pub(crate) struct Pane {
    pub(crate) open: Signal<Option<(String, SessionId)>>,
    pub(crate) transcript: Signal<Transcript>,
    pub(crate) older_done: Signal<bool>,
    /// The session's history has arrived (or came from `App::seen`): until then the transcript shows nothing.
    pub(crate) loaded: Signal<bool>,
    /// Keys of open folds in the agent panel.
    pub(crate) expanded: Signal<BTreeSet<String>>,
    /// The right panel's tabs, the active one, and whether it shows.
    pub(crate) side: Signal<SideTabs>,
    /// What fills the session's context window, as its host last counted it, or why it could not; `None` until
    /// asked.
    pub(crate) context_detail: Signal<Option<Result<ContextDetail, String>>>,
    /// The session's CLI process tree, as its host last read it, or why it could not; `None` until asked.
    pub(crate) processes: Signal<Option<Result<SessionProcesses, String>>>,
    pub(crate) loading_older: Signal<bool>,
    pub(crate) composer: Signal<String>,
    /// Images waiting in the composer.
    pub(crate) attached: Signal<Vec<Attached>>,
    /// Other files waiting in the composer.
    pub(crate) attached_files: Signal<Vec<crate::attach_files::AttachedFile>>,
    /// Another session opened here: the transcript's next layout scrolls to its end.
    pub(crate) jump: Signal<bool>,
    /// A session was just created here: the composer takes the keyboard focus as it shows, then clears this.
    pub(crate) focus_composer: Signal<bool>,
    /// The open session's live state on its host: queue, model, branch, context use, changes.
    pub(crate) live: Signal<SessionLive>,
}

impl Pane {
    /// Showing nothing yet, with the right panel open.
    fn new() -> Pane {
        Pane {
            open: Signal::new(None),
            transcript: Signal::new(Transcript::default()),
            older_done: Signal::new(false),
            loaded: Signal::new(false),
            expanded: Signal::new(BTreeSet::new()),
            side: Signal::new(SideTabs::default()),
            context_detail: Signal::new(None),
            processes: Signal::new(None),
            loading_older: Signal::new(false),
            composer: Signal::new(String::new()),
            attached: Signal::new(Vec::new()),
            attached_files: Signal::new(Vec::new()),
            jump: Signal::new(false),
            focus_composer: Signal::new(false),
            live: Signal::new(SessionLive::default()),
        }
    }

    fn shows(self, host: &str, session: &SessionId) -> bool {
        self.open
            .with_untracked(|o| o.as_ref().is_some_and(|(h, id)| h == host && id == session))
    }
}

#[derive(Clone)]
pub(crate) struct App {
    pub(crate) s: State,
    net: UnboundedSender<Cmd>,
    remembered_path: Rc<PathBuf>,
    /// Talking to a host on this machine through `COVE_HOST_SOCKET` (no Tailscale).
    pub(crate) local: bool,
    /// Where images to attach go: the files the picker read on its own thread, or a pasted image.
    /// Files the user picked or pasted, each with its name.
    pub(crate) picked: Sender<Result<Vec<Picked>, String>>,
    /// This window's devtools, asked for `/self-improve`'s debug data.
    pub(crate) devtools: gui::devtools::Local,
    /// The transcripts of sessions opened before, by (host, session id): shown at once when one is opened again,
    /// while its history is fetched anew.
    seen: Rc<std::cell::RefCell<BTreeMap<(String, String), Transcript>>>,
    /// The last id given to a prompt or request sent to a host.
    last_id: Rc<Cell<u64>>,
    /// The terminal the page shows, and everything about showing it.
    pub(crate) term: crate::terminal_page::Terminal,
}

/// The app's root render: in its scope, the theme, the state, the network thread and the window's content.
/// `local`: a host's unix socket to use instead of Tailscale; `channel`: which installed app this is; `devtools`: the
/// handle the window's devtools answer.
pub fn setup(
    local: Option<PathBuf>,
    channel: Channel,
    devtools: gui::devtools::Local,
) -> impl FnOnce() -> Element + Clone + 'static {
    move || {
        gui::component::once::component(move || {
            shadcn::install(cove_theme(), shadcn::VEGA);
            root(start(local, channel, devtools))
        })
        .into_element()
    }
}

/// The page's grey (#191919), also what the window shows where no frame has drawn yet, such as the strip a resize
/// uncovers before the frame at the new size arrives (`main.rs`).
pub(crate) const PAGE_GREY: u32 = 0x191919;

/// Dark, in Claude Code web's greys: a #191919 page, a #1F1F1F sidebar, a #303030 composer, text at #EFEFEF and
/// secondary text at #9C9C9C. Neutral greys with no pure black or white, and surfaces told apart by small steps of
/// lightness rather than by borders.
pub(crate) fn cove_theme() -> shadcn::Theme {
    let grey = |rgb: u32| Color::hex(rgb).to_oklch();
    let mut theme = shadcn::Theme::default().scheme(shadcn::Scheme::Dark);
    let (text, secondary) = (grey(0xEFEFEF), grey(0x9C9C9C));
    theme.colors.dark = theme
        .colors
        .dark
        .background(grey(PAGE_GREY))
        .foreground(text)
        .card(grey(0x303030))
        .card_foreground(text)
        .popover(grey(0x303030))
        .popover_foreground(text)
        .muted(grey(0x252525))
        .muted_foreground(secondary)
        .secondary_foreground(text)
        .accent_foreground(text)
        .sidebar(grey(0x1F1F1F))
        .sidebar_foreground(text)
        .sidebar_accent(grey(0x414141))
        .sidebar_accent_foreground(text)
        .code(grey(0x2A2A2A))
        .code_foreground(text);
    theme
}

/// The state, the mailbox the network thread reports to, and the network thread; reopens the last session.
fn start(local: Option<PathBuf>, channel: Channel, devtools: gui::devtools::Local) -> App {
    let path = state_dir().join(if local.is_some() {
        "dev-hosts.json"
    } else {
        "hosts.json"
    });
    let remembered = Remembered::load(&path);
    let last = remembered.last_session.clone();
    let s = State {
        remembered: Signal::new(remembered),
        sign_in: Signal::new(SignIn::Starting(String::new())),
        hosts: Signal::new(Vec::new()),
        pane: Pane::new(),
        child: Pane::new(),
        folded: Signal::new(BTreeSet::new()),
        settings_open: Signal::labeled("settings_open", false),
        list_open: Signal::labeled("list_open", true),
        unreached: Signal::new(Vec::new()),
        pf_open: Signal::labeled("new_project_open", false),
        cc_open: Signal::labeled("open_from_claude_code_open", false),
        cc_host: Signal::new(None),
        cc_list: Signal::new(None),
        cc_query: Signal::new(String::new()),
        cc_filter: Signal::new(Some(crate::claude_code::ALL.to_owned())),
        cc_opening: Signal::new(false),
        cc_error: Signal::new(None),
        form_host: Signal::new(None),
        pf_name: Signal::new(String::new()),
        pf_path: Signal::new(String::new()),
        pf_error: Signal::new(None),
        pf_home: Signal::new(None),
        pf_recent: Signal::new(Vec::new()),
        pf_root: Signal::new(String::new()),
        pf_listings: Signal::new(BTreeMap::new()),
        images: Signal::new(BTreeMap::new()),
        texts: Signal::new(BTreeMap::new()),
        statuses: Signal::new(BTreeMap::new()),
        recapping: Signal::new(BTreeSet::new()),
        undelivered: Signal::new(None),
        sending: Signal::new(Vec::new()),
        waiting: Signal::new(Vec::new()),
        deleting: Signal::new(None),
        restarting: Signal::new(None),
        archiving: Signal::new(BTreeSet::new()),
        reopen: Signal::new(last),
        now: Signal::new(now_unix()),
    };
    // Each run sets the next minute's timer; a run made by that timer disposes the previous one with it.
    gui::Effect::new(move || {
        let _ = s.now.get();
        gui::clock::after(std::time::Duration::from_secs(60), move || {
            s.now.set(now_unix())
        });
    });
    let (tx, rx): (UnboundedSender<Cmd>, UnboundedReceiver<Cmd>) = unbounded_channel();
    let next_image = Rc::new(Cell::new(0));
    let picked = {
        let next_image = Rc::clone(&next_image);
        gui::mailbox(move |files: Result<Vec<Picked>, String>| match files {
            Ok(files) => {
                for (name, bytes) in files {
                    if crate::attach_images::media_type(&bytes).is_some() {
                        conversation::add_image(s.pane, &next_image, &bytes);
                    } else {
                        conversation::add_file(s.pane, &next_image, name, bytes);
                    }
                }
            }
            Err(e) => fail(e),
        })
    };
    let app = App {
        s,
        net: tx,
        remembered_path: Rc::new(path),
        local: local.is_some(),
        picked,
        devtools,
        seen: Rc::default(),
        last_id: Rc::default(),
        term: crate::terminal_page::Terminal::new(),
    };
    let opener = app.clone();
    let clicks: Clicks = gui::mailbox(move |(host, session): (String, SessionId)| {
        open_session(&opener, host, session)
    });
    let handler = app.clone();
    let mail = gui::mailbox(move |n: Note| on_note(&handler, &clicks, n));
    crate::net::start(local, channel, rx, move |n| {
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
        Note::Connected { host, up } => with_host(s, &host, |h| {
            h.up = up;
            h.pool.clear();
            h.accounts.clear();
        }),
        Note::Pool {
            host,
            label,
            platform,
            accounts,
        } => with_host(s, &host, |h| {
            h.pool = label;
            h.platform = platform;
            h.accounts = accounts;
        }),
        Note::Models { host, models } => with_host(s, &host, |h| h.models = Some(models)),
        Note::Scanned { host, result } => {
            with_host(s, &host, |h| {
                h.scanning = false;
                if let Ok(models) = &result {
                    h.models = Some(models.clone());
                }
            });
            if let Err(e) = result {
                fail(format!("{host}: scanning models: {e}"));
            }
        }
        Note::Recapped {
            host,
            session,
            result,
        } => {
            s.recapping.update(|r| {
                r.remove(&(host.clone(), session.0.clone()));
            });
            if let Err(e) = result {
                fail(format!("{host}: recap: {e}"));
            }
        }
        Note::HostSettings { host, settings } => with_host(s, &host, |h| h.settings = Some(settings)),
        Note::Projects {
            host,
            projects,
            models,
            settings,
        } => with_host(s, &host, |h| {
            h.models = models;
            h.settings = settings;
            let old = std::mem::take(&mut h.projects);
            h.projects = projects
                .into_iter()
                .map(|p| {
                    let (sessions, terminals) = old
                        .iter()
                        .find(|o| o.project.id == p.id)
                        .map(|o| (o.sessions.clone(), o.terminals.clone()))
                        .unwrap_or_default();
                    ProjectView {
                        project: p,
                        sessions,
                        terminals,
                    }
                })
                .collect();
        }),
        Note::Sessions {
            host,
            project,
            sessions,
        } => {
            relist_if_unknown(app, &host, &project);
            s.statuses.update(|m| {
                for x in &sessions {
                    m.entry((host.clone(), x.id.0.clone())).or_insert(x.status);
                }
            });
            let wanted = s
                .reopen
                .get_untracked()
                .filter(|(h, id)| *h == host && sessions.iter().any(|x| x.id == *id));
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
        Note::Delivered { id } => {
            s.sending.update(|v| {
                if let Some(p) = v.iter_mut().find(|p| p.id == id) {
                    p.delivered = true;
                }
            });
            gui::clock::after(SHOWN_WITHIN, move || {
                s.sending.update(|v| v.retain(|p| p.id != id));
            });
        }
        Note::Undelivered {
            id,
            host,
            session,
            text,
            images,
            files,
            error,
        } => gui::batch(|| {
            s.sending.update(|v| v.retain(|p| p.id != id));
            s.undelivered.set(Some(Undelivered {
                host,
                session,
                text,
                images,
                files,
                error,
            }));
        }),
        Note::Answered { id, error } => answered(s, id, error),
        Note::SessionArchived {
            host,
            session,
            error,
        } => session_archived(app, host, session, error),
        Note::ProjectDeleted { host, project } => {
            let mut gone = Vec::new();
            let mut ended = Vec::new();
            with_host(s, &host, |h| {
                if let Some(i) = h.projects.iter().position(|p| p.project.id == project) {
                    let p = h.projects.remove(i);
                    gone = p.sessions.into_iter().map(|x| x.id).collect();
                    ended = p.terminals.into_iter().map(|x| x.id).collect();
                }
            });
            for id in &ended {
                crate::terminal_page::gone(app, &host, id);
            }
            for id in &gone {
                if let Some(pane) = pane_showing(s, &host, id) {
                    clear_pane(app, pane);
                }
            }
            if s.remembered.with_untracked(|r| {
                r.last_session
                    .as_ref()
                    .is_some_and(|(h, id)| *h == host && gone.contains(id))
            }) {
                forget_last(app);
            }
        }
        Note::Status { host, push } => {
            if let ControlPush::StatusChanged { project, .. } = &push {
                relist_if_unknown(app, &host, project);
            }
            status_changed(app, clicks, &host, &push);
        }
        Note::ProjectCreated { host, .. }
            if !s.pf_open.get_untracked()
                || s.form_host.get_untracked().as_deref() != Some(host.as_str()) => {}
        Note::ProjectCreated { error: Some(e), .. } => s.pf_error.set(Some(e)),
        Note::ProjectCreated { error: None, .. } => gui::batch(|| {
            s.pf_open.set(false);
            s.pf_name.set(String::new());
            s.pf_path.set(String::new());
            s.pf_error.set(None);
        }),
        Note::SessionCreated { host, session } => {
            let id = session.id.clone();
            with_host(s, &host, |h| {
                if let Some(p) = h
                    .projects
                    .iter_mut()
                    .find(|p| p.project.id == session.project_id)
                    && !p.sessions.iter().any(|x| x.id == session.id)
                {
                    p.sessions.insert(0, session.clone());
                }
            });
            // A side chat opens in its parent's side panel, on its bar, the parent staying in the main pane; a fork
            // opens as a session of its own.
            if let Some(parent) = &session.parent {
                let key = (host.clone(), parent.session.clone());
                s.pane
                    .side
                    .update(|t| t.open(Some(&key), crate::side_tabs::SideTab::Child(id.clone())));
                show_child(app, host.clone(), id.clone());
            } else {
                open_session(app, host.clone(), id.clone());
            }
            if let Some(pane) = pane_showing(s, &host, &id) {
                pane.focus_composer.set(true);
            }
        }
        Note::Mode {
            host,
            session,
            mode,
        } => store_info(s, &host, &session, |x| x.mode = mode),
        Note::Model {
            host,
            session,
            model,
        } => store_info(s, &host, &session, |x| x.model = model),
        Note::Effort {
            host,
            session,
            effort,
        } => store_info(s, &host, &session, |x| x.effort = effort),
        Note::Shells {
            host,
            session,
            shells,
        } => store_info(s, &host, &session, |x| x.shells = shells),
        Note::Live {
            host,
            session,
            live,
        } => {
            shown_by_host(s, &host, &session, |text| {
                live.queue.iter().any(|q| q.text == text)
            });
            if let Some(pane) = pane_showing(s, &host, &session) {
                pane.live.set(live);
            }
        }
        Note::ContextDetail {
            host,
            session,
            detail,
        } => {
            if let Some(pane) = pane_showing(s, &host, &session) {
                pane.context_detail.set(Some(detail));
            }
        }
        Note::Processes {
            host,
            session,
            processes,
        } => {
            if let Some(pane) = pane_showing(s, &host, &session) {
                pane.processes.set(Some(processes));
            }
        }
        Note::Event { host, ev } => {
            if let EventKind::UserPrompt { from: None, .. } = &ev.kind {
                shown_by_host(s, &host, &ev.session, |_| true);
            }
            if let Some(pane) = pane_showing(s, &host, &ev.session) {
                fetch_images(app, &host, std::slice::from_ref(&ev));
                pane.transcript.update(|t| t.apply(ev));
            }
        }
        Note::Opened {
            host,
            session,
            events,
        } => {
            if let Some(pane) = pane_showing(s, &host, &session) {
                fetch_images(app, &host, &events);
                let mut t = Transcript::default();
                for ev in events {
                    t.apply(ev);
                }
                gui::batch(|| {
                    pane.transcript.update(|old| *old = t);
                    pane.loaded.set(true);
                });
            }
        }
        Note::Older {
            host,
            session,
            events,
        } => {
            if let Some(pane) = pane_showing(s, &host, &session) {
                fetch_images(app, &host, &events);
                gui::batch(|| {
                    if events.is_empty() {
                        pane.older_done.set(true);
                    } else {
                        pane.transcript.update(|t| t.prepend(events));
                    }
                    pane.loading_older.set(false);
                });
            }
        }
        Note::ClaudeCodeSessions { host, listing } => crate::claude_code::listed(s, &host, listing),
        Note::ClaudeCodeOpened { host, error } => crate::claude_code::opened(s, &host, error),
        Note::Folders {
            host,
            asked,
            listing,
        } => {
            if s.pf_open.get_untracked()
                && s.form_host.get_untracked().as_deref() == Some(host.as_str())
            {
                gui::batch(|| match (asked, listing) {
                    (None, Ok(f)) => {
                        s.pf_home.set(Some(Ok(f.path.clone())));
                        s.pf_recent.set(f.recent);
                        s.pf_root.set(f.path.clone());
                        s.pf_listings.update(|m| {
                            m.insert(f.path, Listing::Ready(f.folders));
                        });
                    }
                    (None, Err(e)) => s.pf_home.set(Some(Err(e))),
                    (Some(asked), listing) => s.pf_listings.update(|m| {
                        m.insert(
                            asked,
                            listing.map_or_else(Listing::Failed, |f| Listing::Ready(f.folders)),
                        );
                    }),
                });
            }
        }
        Note::Saved { to, result } => match result {
            Ok(()) => {
                let saved = Toast::new(ToastKind::Success, "File saved").description(to.display().to_string());
                // The Finder shows it selected; a phone has no Finder.
                let saved = if cfg!(target_os = "macos") {
                    saved.action(
                        "Reveal in Finder",
                        gui::Callback::new(move |()| {
                            gui::open::reveal(to.clone(), (), gui::port(|_: (gui::open::Opened, ())| {}));
                        }),
                    )
                } else {
                    saved
                };
                toast(saved);
            }
            Err(e) => fail(format!("Could not save {}: {e}", to.display())),
        },
        Note::Image { image, shown } => s.images.update(|m| {
            m.insert(image.0, shown.map_or_else(Shot::Failed, Shot::Ready));
        }),
        Note::Text { key, read } => s.texts.update(|m| {
            m.insert(key, read);
        }),
        Note::Host { host, label, local } => s.hosts.update(|hs| {
            match hs.iter_mut().find(|h| h.name == host) {
                Some(h) => {
                    h.label = label;
                    h.local = local;
                }
                None => hs.push(HostView::new(host, label, local)),
            }
            // This Mac first, the others by name.
            hs.sort_by(|a, b| b.local.cmp(&a.local).then_with(|| a.label.cmp(&b.label)));
        }),
        Note::Unreached { routes } => s.unreached.set(routes),
        Note::Terminals {
            host,
            project,
            terminals,
        } => {
            let mut vanished = Vec::new();
            with_host(s, &host, |h| {
                if let Some(p) = h.projects.iter_mut().find(|p| p.project.id == project) {
                    vanished = p
                        .terminals
                        .iter()
                        .filter(|x| !terminals.iter().any(|t| t.id == x.id))
                        .map(|x| x.id.clone())
                        .collect();
                    p.terminals = terminals;
                }
            });
            // Closed elsewhere (another app, the host): the page leaves it and its forwards stop.
            for id in &vanished {
                crate::terminal_page::gone(app, &host, id);
            }
        }
        Note::TerminalOpened { host, terminal } => {
            let id = terminal.id.clone();
            with_host(s, &host, |h| {
                if let Some(p) = h.projects.iter_mut().find(|p| p.project.id == terminal.project)
                    && !p.terminals.iter().any(|x| x.id == terminal.id)
                {
                    p.terminals.push(terminal);
                }
            });
            crate::terminal_page::open_terminal(app, host, id);
        }
        Note::TerminalsUnsupported { host } => fail(format!(
            "Update cove-host on {} to use terminals",
            host_label(s, &host)
        )),
        Note::TermFrame {
            host,
            terminal,
            frame,
        } => crate::terminal_page::on_frame(app, &host, &terminal, frame),
        Note::TermGone { host, terminal } => crate::terminal_page::gone(app, &host, &terminal),
        Note::TermProcesses {
            host,
            terminal,
            processes,
        } => crate::terminal_page::processes_of(app, &host, &terminal, processes),
        Note::TermPorts {
            host,
            terminal,
            ports,
        } => crate::terminal_page::ports_of(app, &host, &terminal, ports),
        Note::Forwarding {
            host,
            terminal,
            port,
            local,
        } => crate::terminal_page::forwarding(app, host, terminal, port, local),
        Note::Failed(message) => fail(message),
        Note::Synced(message) => {
            toast(Toast::new(ToastKind::Success, message));
        }
    }
}

/// Tells of a failure in a toast.
pub(crate) fn fail(message: impl Into<String>) {
    toast(Toast::new(ToastKind::Error, message));
}

/// A push named a project the sidebar does not hold (another client made it): list the host again, which
/// brings the project and its sessions.
fn relist_if_unknown(app: &App, host: &str, project: &ProjectId) {
    let known = app.s.hosts.with_untracked(|hs| {
        hs.iter()
            .filter(|h| h.name == host)
            .flat_map(|h| &h.projects)
            .any(|p| p.project.id == *project)
    });
    if !known {
        send(
            app,
            Cmd::Refresh {
                host: host.to_owned(),
            },
        );
    }
}

/// A session's status changed: the sidebar shows it, and a notification tells of it when the rules say so.
fn status_changed(app: &App, clicks: &Clicks, host: &str, push: &ControlPush) {
    let s = app.s;
    let ControlPush::StatusChanged {
        session,
        title,
        status,
        reason,
        ..
    } = push
    else {
        return;
    };
    with_host(s, host, |h| {
        if let Some(x) = h
            .projects
            .iter_mut()
            .flat_map(|p| p.sessions.iter_mut())
            .find(|x| x.id == *session)
        {
            x.title.clone_from(title);
            x.status = *status;
        }
    });
    let mut prev = None;
    s.statuses
        .update(|m| prev = m.insert((host.to_owned(), session.0.clone()), *status));
    tracing::debug!(%host, session = %session.0, ?prev, ?status, "session status changed");
    let visible = pane_showing(s, host, session).map(|_| session.clone());
    let finished = matches!(
        prev,
        Some(SessionStatus::Running | SessionStatus::WaitingForUser)
    ) && *status == SessionStatus::Idle
        && reason.is_none();
    if finished && !seen(s, host, session) {
        recap_if_still_away(app, host, session);
    }
    let Some(note) = prev.and_then(|p| {
        notify_rules::decide(p, push, visible.as_ref(), gui::interact::window_active())
    }) else {
        return;
    };
    let (clicks, host, session) = (clicks.clone(), host.to_owned(), note.session.clone());
    let posted = crate::notify::post(&note, move || {
        // The window closed: nothing to open.
        let _ = clicks.send((host, session));
    });
    if let Err(e) = posted {
        fail(e);
    }
}

/// How long the owner stays away from a session that finished before the host is asked for its recap, so it is
/// ready when they come back. Under the host's idle limit (5 minutes), while the session's CLI still runs warm.
const RECAP_AWAY: std::time::Duration = std::time::Duration::from_secs(180);

/// Whether the owner sees `session`: it is in a pane of the focused window.
fn seen(s: State, host: &str, session: &SessionId) -> bool {
    gui::interact::window_active() && pane_showing(s, host, session).is_some()
}

/// After `RECAP_AWAY`, asks `host` for the recap of `session` if it is still idle and still unseen.
fn recap_if_still_away(app: &App, host: &str, session: &SessionId) {
    let (app, host, session) = (app.clone(), host.to_owned(), session.clone());
    gui::clock::after(RECAP_AWAY, move || {
        let s = app.s;
        let idle = s.statuses.with_untracked(|m| {
            m.get(&(host.clone(), session.0.clone())) == Some(&SessionStatus::Idle)
        });
        if idle && !seen(s, &host, &session) {
            request(
                &app,
                host.clone(),
                Request::Recap {
                    session: session.clone(),
                    owner: false,
                },
            );
        }
    });
}

/// Asks for the images of user messages among `events` that are not loaded or loading.
fn fetch_images(app: &App, host: &str, events: &[SessionEvent]) {
    for ev in events {
        let EventKind::UserPrompt { images, .. } = &ev.kind else {
            continue;
        };
        for id in images {
            let mut wanted = false;
            app.s.images.update(|m| {
                if !m.contains_key(&id.0) {
                    m.insert(id.0.clone(), Shot::Loading);
                    wanted = true;
                }
            });
            if wanted {
                send(
                    app,
                    Cmd::GetImage {
                        host: host.to_owned(),
                        session: ev.session.clone(),
                        image: id.clone(),
                    },
                );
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

/// The pane that shows `session` of `host`: the main one, or the side panel's for a child session.
fn pane_showing(s: State, host: &str, session: &SessionId) -> Option<Pane> {
    [s.pane, s.child]
        .into_iter()
        .find(|p| p.shows(host, session))
}

/// The session the pane shows. Tracks it.
pub(crate) fn shown_session(s: State) -> Option<(String, SessionId)> {
    s.pane.open.get()
}

fn stop_streaming(app: &App, pane: Pane) {
    if let Some((host, session)) = pane.open.get_untracked() {
        app.seen.borrow_mut().insert(
            (host.clone(), session.0.clone()),
            pane.transcript.get_untracked(),
        );
        send(app, Cmd::Close { host, session });
    }
}

/// Pane `pane` goes back to the start page: its session was archived, deleted or its host removed.
fn clear_pane(app: &App, pane: Pane) {
    stop_streaming(app, pane);
    gui::batch(|| {
        pane.open.set(None);
        pane.context_detail.set(None);
        pane.processes.set(None);
        pane.transcript.update(|t| *t = Transcript::default());
    });
}

/// The first delivered prompt to `session` on `host` that `shows` (by its text) leaves the screen: the host shows
/// it now.
fn shown_by_host(s: State, host: &str, session: &SessionId, shows: impl Fn(&str) -> bool) {
    let at = s.sending.with_untracked(|v| {
        v.iter().position(|p| {
            p.delivered
                && p.prompt.host == host
                && p.prompt.session == *session
                && shows(&p.prompt.text)
        })
    });
    if let Some(at) = at {
        s.sending.update(|v| {
            v.remove(at);
        });
    }
}

/// The next id for a prompt or request sent to a host.
pub(crate) fn next_id(app: &App) -> u64 {
    let id = app.last_id.get().wrapping_add(1);
    app.last_id.set(id);
    id
}

/// Sends `req` to `host` and keeps it in `s.waiting` until the host answers. If no answer came within `LATE`, a
/// loading toast says what it waits for, unless a button shows that already (`late_words`).
pub(crate) fn request(app: &App, host: String, req: Request) {
    let s = app.s;
    let id = next_id(app);
    if let Some(words) = late_words(&req, &host_label(s, &host)) {
        gui::clock::after(LATE, move || {
            if s.waiting.with_untracked(|w| w.iter().any(|x| x.id == id)) {
                let shown = shadcn::toast::loading(words.clone());
                s.waiting.update(|w| {
                    if let Some(x) = w.iter_mut().find(|x| x.id == id) {
                        x.toast = Some(shown);
                    }
                });
            }
        });
    }
    s.waiting.update(|w| {
        w.push(Waiting {
            id,
            req: req.clone(),
            toast: None,
        });
    });
    send(app, Cmd::Send { id, host, req });
}

/// What the toast of `req` to host `label` says while it waits; `None` for a request whose own button shows that
/// it waits (Stop, the answers to Claude's cards) or that the owner did not ask for (a recap).
fn late_words(req: &Request, label: &str) -> Option<String> {
    let what = match req {
        Request::Interrupt { .. }
        | Request::AnswerPermission { .. }
        | Request::AnswerQuestion { .. }
        | Request::AnswerPlan { .. }
        | Request::AnswerElicitation { .. }
        | Request::Recap { .. } => return None,
        Request::RestartCli { .. } => "Restarting Claude".to_owned(),
        Request::KillProcess { pid, .. } | Request::KillTerminalProcess { pid, .. } => {
            format!("Stopping process {pid}")
        }
        Request::StopTask { .. } => "Stopping the task".to_owned(),
        Request::SetPermissionMode { .. } => "Switching the mode".to_owned(),
        Request::SetModel { .. } => "Switching the model".to_owned(),
        Request::SetEffort { .. } => "Switching the effort".to_owned(),
        Request::SetAccount { .. } => "Switching the account".to_owned(),
        Request::RestartHost { .. } => "Restarting cove-host".to_owned(),
        Request::SteerQueued { .. } => "Sending the queued message".to_owned(),
        Request::EditQueued { .. }
        | Request::RemoveQueued { .. }
        | Request::ReorderQueue { .. } => "Changing the queue".to_owned(),
        _ => return Some(format!("Waiting for {label}…")),
    };
    Some(format!("{what} on {label}…"))
}

/// The host answered request `id`: it stops waiting, and its toast goes, or says why it failed.
fn answered(s: State, id: u64, error: Option<String>) {
    let Some(done) = s
        .waiting
        .with_untracked(|w| w.iter().find(|x| x.id == id).cloned())
    else {
        return;
    };
    s.waiting.update(|w| w.retain(|x| x.id != id));
    match (done.toast, error) {
        (Some(shown), Some(e)) => shadcn::toast::update(shown, Toast::new(ToastKind::Error, e)),
        (Some(shown), None) => shadcn::toast::dismiss(shown),
        (None, Some(e)) => fail(e),
        (None, None) => {}
    }
}

/// Whether a request that `is` picks out still waits for its host's answer.
pub(crate) fn waiting_for(s: State, is: impl Fn(&Request) -> bool) -> bool {
    s.waiting.with(|w| w.iter().any(|x| is(&x.req)))
}

pub(crate) fn send(app: &App, cmd: Cmd) {
    if app.net.send(cmd).is_err() {
        fail("The network thread has stopped; restart cove.");
    }
}

/// Sends a request about `pane`'s session, built from its id.
pub(crate) fn send_open(app: &App, pane: Pane, req: impl FnOnce(SessionId) -> Request) {
    if let Some((host, session)) = pane.open.get_untracked() {
        request(app, host, req(session));
    }
}

pub(crate) fn save_remembered(app: &App) {
    let saved = app
        .s
        .remembered
        .with_untracked(|r| r.save(&app.remembered_path));
    if let Err(e) = saved {
        fail(format!(
            "Could not save {}: {e}",
            app.remembered_path.display()
        ));
    }
}

/// Archives a session: the host stops it and leaves it out of the list; a prompt to it later brings it back.
/// Its row and pane stay sealed until the host answers.
pub(crate) fn archive_session(app: &App, host: String, session: SessionId) {
    let key = (host.clone(), session.clone());
    if app.s.archiving.with_untracked(|a| a.contains(&key)) {
        return;
    }
    app.s.archiving.update(|a| {
        a.insert(key);
    });
    send(app, Cmd::ArchiveSession { host, session });
}

/// The host answered an archive: on success the row and pane go in one frame, on failure the seal lifts.
fn session_archived(app: &App, host: String, session: SessionId, error: Option<String>) {
    let s = app.s;
    let key = (host, session);
    gui::batch(|| {
        s.archiving.update(|a| {
            a.remove(&key);
        });
        if error.is_some() {
            return;
        }
        let (host, session) = (&key.0, &key.1);
        with_host(s, host, |h| {
            for p in &mut h.projects {
                p.sessions.retain(|x| x.id != *session);
            }
        });
        if let Some(pane) = pane_showing(s, host, session) {
            clear_pane(app, pane);
        }
    });
    if let Some(e) = error {
        fail(format!("{}: could not archive the session: {e}", key.0));
    } else if s
        .remembered
        .with_untracked(|r| r.last_session.as_ref() == Some(&key))
    {
        forget_last(app);
    }
}

/// Shows `session` of `host` in the pane, unless it already shows it.
pub(crate) fn open_session(app: &App, host: String, session: SessionId) {
    let s = app.s;
    crate::terminal_page::leave(app);
    s.settings_open.set(false);
    s.list_open.set(false);
    if pane_showing(s, &host, &session).is_none() {
        show_in(app, s.pane, host, session);
    }
}

/// Opens `session` of `host` in `pane`, in place of what it showed, and remembers it as the last session.
fn show_in(app: &App, pane: Pane, host: String, session: SessionId) {
    app.s
        .remembered
        .update(|r| r.last_session = Some((host.clone(), session.clone())));
    save_remembered(app);
    load_into(app, pane, host, session);
}

/// Shows child session `session` of `host` in the side panel's pane, unless it shows it already.
pub(crate) fn show_child(app: &App, host: String, session: SessionId) {
    if !app.s.child.shows(&host, &session) {
        load_into(app, app.s.child, host, session);
    }
}

/// Loads `session` of `host` into `pane`, in place of what it showed.
fn load_into(app: &App, pane: Pane, host: String, session: SessionId) {
    // Keep the session being left, and show the one being opened as it was last seen.
    stop_streaming(app, pane);
    let cached = app
        .seen
        .borrow()
        .get(&(host.clone(), session.0.clone()))
        .cloned();
    gui::batch(|| {
        pane.loaded.set(cached.is_some());
        pane.expanded.update(BTreeSet::clear);
        pane.context_detail.set(None);
        pane.processes.set(None);
        pane.transcript.update(|t| *t = cached.unwrap_or_default());
        pane.older_done.set(false);
        pane.loading_older.set(false);
        pane.attached.set(Vec::new());
        pane.attached_files.set(Vec::new());
        pane.live.set(SessionLive::default());
        pane.open.set(Some((host.clone(), session.clone())));
    });
    pane.jump.set(true);
    send(app, Cmd::Open { host, session });
}

/// Starts a session in `project` of `host`, in the mode, model and effort last picked; it opens once the host made it.
pub(crate) fn new_session(app: &App, host: String, project: ProjectId) {
    let (mode, model, effort) = app
        .s
        .remembered
        .with_untracked(|r| (r.last_mode, r.last_model.clone(), r.last_effort));
    send(
        app,
        Cmd::CreateSession {
            host,
            project,
            mode,
            model,
            effort,
            parent: None,
        },
    );
}

/// Starts a fork or side chat of `session` of `host` from its point `at` (`None`: its latest). Once the host made
/// it, a fork opens as a session of its own and a side chat in the session's side panel.
pub(crate) fn new_child(
    app: &App,
    host: String,
    session: SessionId,
    kind: cove_proto::ChildKind,
    at: Option<u64>,
) {
    let Some((_, project)) = app
        .s
        .hosts
        .with_untracked(|hs| find_session(hs, &host, &session))
    else {
        return;
    };
    send(
        app,
        Cmd::CreateSession {
            host,
            project: project.id,
            mode: PermissionMode::Default,
            model: None,
            effort: None,
            parent: Some(cove_proto::NewChild { session, at, kind }),
        },
    );
}

/// `pane`'s session as its host last told. Tracks the pane's session and `hosts`.
pub(crate) fn open_info(s: State, pane: Pane) -> Option<SessionInfo> {
    let (host, id) = pane.open.get()?;
    s.hosts
        .with(|hs| find_session(hs, &host, &id))
        .map(|(x, _)| x)
}

/// `pane`'s session's permission mode, as its host last told. Tracks the pane's session and `hosts`.
pub(crate) fn open_mode(s: State, pane: Pane) -> PermissionMode {
    let Some((host, id)) = pane.open.get() else {
        return PermissionMode::default();
    };
    s.hosts
        .with(|hs| find_session(hs, &host, &id))
        .map(|(x, _)| x.mode)
        .unwrap_or_default()
}

/// Switches `pane`'s session to `mode`, and remembers it for new sessions.
pub(crate) fn set_open_mode(app: &App, pane: Pane, mode: PermissionMode) {
    let s = app.s;
    let Some((host, session)) = pane.open.get_untracked() else {
        return;
    };
    store_info(s, &host, &session, |x| x.mode = mode);
    s.remembered.update(|r| r.last_mode = mode);
    save_remembered(app);
    request(app, host, Request::SetPermissionMode { session, mode });
}

/// Switches `pane`'s session to `model` (`None`: Claude's default), and remembers it for new sessions.
pub(crate) fn set_open_model(app: &App, pane: Pane, model: Option<String>) {
    let s = app.s;
    let Some((host, session)) = pane.open.get_untracked() else {
        return;
    };
    let stored = model.clone();
    store_info(s, &host, &session, |x| x.model = stored);
    s.remembered.update(|r| r.last_model.clone_from(&model));
    save_remembered(app);
    request(app, host, Request::SetModel { session, model });
}

/// Switches `pane`'s session to `effort` (`None`: Claude's default), and remembers it for new sessions.
pub(crate) fn set_open_effort(app: &App, pane: Pane, effort: Option<Effort>) {
    let s = app.s;
    let Some((host, session)) = pane.open.get_untracked() else {
        return;
    };
    store_info(s, &host, &session, |x| x.effort = effort);
    s.remembered.update(|r| r.last_effort = effort);
    save_remembered(app);
    request(app, host, Request::SetEffort { session, effort });
}

/// Applies `f` to `session` of `host` in the client's copy of the host's sessions.
fn store_info(s: State, host: &str, session: &SessionId, f: impl FnOnce(&mut SessionInfo)) {
    with_host(s, host, |h| {
        if let Some(x) = h
            .projects
            .iter_mut()
            .flat_map(|p| p.sessions.iter_mut())
            .find(|x| x.id == *session)
        {
            f(x);
        }
    });
}

/// Opens the New project dialog for `host` and asks it for its home folder and recent folders.
pub(crate) fn new_project(app: &App, host: &str) {
    let s = app.s;
    gui::batch(|| {
        s.form_host.set(Some(host.to_owned()));
        s.pf_name.set(String::new());
        s.pf_path.set(String::new());
        s.pf_error.set(None);
        s.pf_home.set(None);
        s.pf_recent.set(Vec::new());
        s.pf_root.set(String::new());
        s.pf_listings.set(BTreeMap::new());
        s.pf_open.set(true);
    });
    send(
        app,
        Cmd::ListFolders {
            host: host.to_owned(),
            path: None,
        },
    );
}

pub(crate) fn load_older(app: &App, pane: Pane) {
    if pane.loading_older.get_untracked() || pane.older_done.get_untracked() {
        return;
    }
    let Some(before_seq) = pane
        .transcript
        .with_untracked(Transcript::first_seq)
        .filter(|f| *f > 1)
    else {
        return;
    };
    let Some((host, session)) = pane.open.get_untracked() else {
        return;
    };
    pane.loading_older.set(true);
    send(
        app,
        Cmd::LoadBefore {
            host,
            session,
            before_seq,
        },
    );
}

pub(crate) fn open_url(url: &str) {
    gui::open::url(
        url.to_owned(),
        url.to_owned(),
        gui::port(|(opened, url): (gui::open::Opened, String)| {
            if let Err(e) = opened {
                fail(format!("Could not open {url}: {e}"));
            }
        }),
    );
}

pub(crate) fn find_session(
    hosts: &[HostView],
    host: &str,
    id: &SessionId,
) -> Option<(SessionInfo, Project)> {
    hosts
        .iter()
        .filter(|h| h.name == host)
        .flat_map(|h| h.projects.iter())
        .find_map(|p| {
            p.sessions
                .iter()
                .find(|x| x.id == *id)
                .map(|x| (x.clone(), p.project.clone()))
        })
}

/// The project a new session goes to: the shown session's, else the one last open; `None` when neither is
/// listed. Tracks `hosts`, the pane and `remembered`.
pub(crate) fn current_project(s: State) -> Option<(String, ProjectId)> {
    let (host, id) = shown_session(s).or_else(|| s.remembered.with(|r| r.last_session.clone()))?;
    s.hosts
        .with(|hs| find_session(hs, &host, &id))
        .map(|(_, p)| (host, p.id))
}

/// The host a "New project" without one goes to: the first connected, else this Mac.
pub(crate) fn default_host(s: State) -> Option<String> {
    s.hosts.with_untracked(|hs| {
        hs.iter()
            .find(|h| h.up)
            .or_else(|| hs.iter().find(|h| h.local))
            .map(|h| h.name.clone())
    })
}

/// What host `host` is called on screen: its label, else the key without `cove-host-`. Untracked: a
/// host's label is set when it is first reached, before anything on screen names it, and `each` rows
/// must not read the host list.
pub(crate) fn host_label(s: State, host: &str) -> String {
    s.hosts
        .with_untracked(|hs| hs.iter().find(|h| h.name == host).map(|h| h.label.clone()))
        .unwrap_or_else(|| host.strip_prefix("cove-host-").unwrap_or(host).to_owned())
}

/// Session `session` of host `host` (its key) as a `cove://` link, which cove's agent tools (`send`, `status`,
/// `transcript`) take, so another agent knows which session is meant.
pub(crate) fn session_link(host: &str, session: &SessionId) -> String {
    cove_proto::SessionLink {
        host_id: host.to_owned(),
        session: session.clone(),
    }
    .to_string()
}

/// Puts the session's link on the clipboard and says so.
pub(crate) fn copy_session_link(host: &str, session: &SessionId) {
    let link = session_link(host, session);
    gui::clipboard::write(
        link.clone(),
        link,
        gui::port(
            |(wrote, link): (gui::clipboard::Wrote, String)| match wrote {
                Ok(()) => {
                    toast(Toast::new(ToastKind::Success, "Link copied").description(link));
                }
                Err(e) => fail(format!("Could not copy the link: {e}")),
            },
        ),
    );
}

/// Seconds since the Unix epoch, now.
pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

// ── views ────────────────────────────────────────────────────────────────────

pub(crate) fn column(gap: f32) -> Div {
    div()
        .display(Display::Flex)
        .flex_direction(FlexDirection::Column)
        .gap(gap)
}

pub(crate) fn row(gap: f32) -> Div {
    div()
        .display(Display::Flex)
        .flex_direction(FlexDirection::Row)
        .align_items(Align::Center)
        .gap(gap)
}

pub(crate) fn mono(s: impl Into<String>) -> Div {
    div()
        .font_family(FontFamily::GEIST_MONO)
        .text_size(12.0)
        .line_height(18.0)
        .child(text(s.into()))
}

pub(crate) fn status_color(status: SessionStatus) -> Color {
    let t = theme();
    match status {
        SessionStatus::Idle => t.muted_foreground,
        SessionStatus::Running => Color::hex(BLUE),
        SessionStatus::WaitingForUser => Color::hex(AMBER),
        SessionStatus::Stopped => t.destructive,
    }
}

/// A small round dot of `color`.
pub(crate) fn dot(color: Color, size: f32) -> Div {
    div()
        .width(size)
        .height(size)
        .radius(size / 2.0)
        .background(color)
        .flex_shrink(0.0)
}

/// The window's title bar is transparent and toolbar-tall (`main.rs`): the app runs up to the top edge and macOS
/// draws its close, minimize and zoom buttons over the top-left corner, where `gui::environment::window_buttons`
/// says. The top row of the sidebar and of the page is this tall from the top edge, so it centres on the buttons'
/// line (tracked); the bar still moves the window, and clicks on it still reach the app. In full screen there are
/// no buttons over the app and the row is a plain header's height.
pub(crate) fn title_row_height() -> f32 {
    gui::environment::window_buttons().map_or(44.0, |b| b.y * 2.0 + b.height)
}

/// Where the sidebar's top row starts: after the window's buttons and a gap, or at the sidebar's own inset when
/// there are none (tracked).
pub(crate) fn title_row_start() -> f32 {
    gui::environment::window_buttons().map_or(16.0, |b| b.right() + 12.0)
}

/// Narrower than this, one page shows at a time: the session list, or the open session (a phone).
const NARROW: f32 = 640.0;

/// Space under the content at the window's bottom edge: its own `gap`, or what the system draws over the bottom (a
/// phone's home indicator) when that is more; the larger of the two, not their sum (tracked).
pub(crate) fn bottom_gap(gap: f32) -> f32 {
    gui::environment::safe_area().map_or(gap, |e| e.bottom.max(gap))
}

/// The window is too narrow for the sidebar beside the page (tracked).
pub(crate) fn narrow() -> bool {
    gui::environment::window_size().is_some_and(|(width, _)| width < NARROW)
}

fn root(app: App) -> Element {
    let t = theme();
    let main = app.clone();
    // What the system draws over (a phone's status bar and notch) stays clear; at the bottom, the content along the
    // edge keeps clear of it itself (`bottom_gap`), so the page's own margin and the inset do not add up.
    let inset =
        |side: fn(gui::Edges<f32>) -> f32| move || gui::environment::safe_area().map_or(0.0, side);
    div()
        .size(pct(100.0))
        .display(Display::Flex)
        .background(t.background)
        .text_color(t.foreground)
        .text_size(14.0)
        .padding_top(inset(|e| e.top))
        .padding_right(inset(|e| e.right))
        .padding_left(inset(|e| e.left))
        .child(dynamic_view(narrow, move |narrow| {
            if *narrow {
                one_page(main.clone())
            } else {
                row(0.0)
                    .size(pct(100.0))
                    .child(sidebar::sidebar(main.clone(), false))
                    .child(
                        column(0.0)
                            .flex_grow(1.0)
                            .min_width(0.0)
                            .height(pct(100.0))
                            .child(page(main.clone())),
                    )
                    .into_element()
            }
        }))
        .child(dialogs::new_project(app.clone()))
        .child(crate::claude_code::view(app.clone()))
        .child(dialogs::delete_project(app.clone()))
        .child(dialogs::restart_host(app))
        .child(toaster_at(shadcn::ToasterPosition::TopCenter))
        .into_element()
}

/// Settings, the open terminal, or the open session.
fn page(app: App) -> Element {
    let (settings_open, terminal) = (app.s.settings_open, app.term.open);
    dynamic_view(
        move || (settings_open.get(), terminal.with(Option::is_some)),
        move |(settings, terminal)| {
            if *settings {
                settings::settings(app.clone())
            } else if *terminal {
                crate::terminal_page::page(app.clone())
            } else {
                conversation::page(app.clone())
            }
        },
    )
    .into_element()
}

/// A narrow screen: the session list across it, or the page with a way back to the list.
fn one_page(app: App) -> Element {
    let s = app.s;
    dynamic_view(
        move || s.list_open.get() && !s.settings_open.get(),
        move |list| {
            if *list {
                sidebar::sidebar(app.clone(), true)
            } else {
                column(0.0)
                    .size(pct(100.0))
                    .child(page(app.clone()))
                    .into_element()
            }
        },
    )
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
        let mut scenario = gui::app::Scenario::measuring(
            setup(socket, Channel::Release, gui::devtools::Local::new()),
            1280,
            852,
            1.0,
        )
        .unwrap();
        // COVE_WINDOW_INACTIVE: the window starts without the keyboard focus, as cove.app opened in the background.
        if std::env::var_os("COVE_WINDOW_INACTIVE").is_some() {
            scenario.set_window_active(false);
        }
        let mut session = gui::devtools::Session::new(scenario).unwrap();
        let mut done = 0;
        loop {
            let script = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = script
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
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
            println!(
                "> {line}\n{}",
                answer.lines().take(12).collect::<Vec<_>>().join("\n")
            );
        }
    }

    /// Renders a made-up transcript (prompt, thinking, text between folded step groups) headless into
    /// `target/mock.png`, with no host: `cargo test -p cove mock_transcript -- --ignored`.
    #[test]
    #[ignore = "development aid: writes a picture"]
    fn mock_transcript() {
        use cove_proto::{EventKind, SessionEvent};
        let session = SessionId("mock".into());
        let events = vec![
            EventKind::UserPrompt { text: "spacing hơi lớn đó".into(), images: vec![cove_proto::ImageId("wide".into())], files: vec![
                cove_proto::FileRef { id: cove_proto::FileId("a1".into()), name: "cove-host.log".into(), size: 482_311 },
                cove_proto::FileRef { id: cove_proto::FileId("b2".into()), name: "metrics.json".into(), size: 2_140 },
            ], from: None },
            EventKind::Thinking { text: "Looking at the rows.".into() },
            EventKind::Text { text: "Mình sẽ mở Todo, **chuẩn hóa tiêu chí nghiệm thu** và bổ sung ví dụ.".into() },
            EventKind::ToolUse { id: "t1".into(), name: "Bash".into(), input: serde_json::json!({"command": "cargo check"}), server: false },
            EventKind::ToolResult { tool_use_id: "t1".into(), content: serde_json::json!("ok"), is_error: false, structured: None },
            EventKind::Thinking { text: "It compiles.".into() },
            EventKind::Text { text: "A peer session is blocked on my in-progress wiring so it compiles, then message them, which wraps onto a second line.".into() },
            EventKind::ToolUse { id: "t2".into(), name: "Read".into(), input: serde_json::json!({"file_path": "/tmp/shot.png"}), server: false },
            EventKind::ToolResult { tool_use_id: "t2".into(), content: serde_json::json!([{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "mock"}}]), is_error: false, structured: None },
            EventKind::Text { text: "The whole client compiles now:\n\n![the build](shots/wide.png)\n\nand ![a missing one](https://example.invalid/x.png) after.".into() },
            EventKind::Done { cost_usd: Some(10.8576) },
            EventKind::UserPrompt { text: "Done with crates/cove-host/src/session.rs, it is yours to edit.".into(), images: vec![], files: vec![],
                from: Some(cove_proto::PromptFrom::Peer { name: Some("cove-8c".into()), address: "uds:/tmp/cc-socks/25538.sock".into() }) },
            EventKind::ToolUse { id: "q1".into(), name: "AskUserQuestion".into(), input: serde_json::json!({"questions": [
                {"question": "Where should a session's recap show?", "header": "Recap", "multiSelect": false, "options": [
                    {"label": "Details tab (Recommended)", "description": ""}, {"label": "Above the composer", "description": ""}]},
                {"question": "Which titles should the AI rename?", "header": "Titles", "multiSelect": true, "options": [
                    {"label": "Auto titles", "description": ""}, {"label": "All", "description": ""}]}]}), server: false },
            EventKind::ToolResult { tool_use_id: "q1".into(), content: serde_json::json!("answered"), is_error: false,
                structured: Some(serde_json::json!({"answers": {"Where should a session's recap show?": "Details tab (Recommended)"}})) },
            EventKind::Thinking { text: "Details tab it is.".into() },
            EventKind::ToolUse { id: "t6".into(), name: "Bash".into(), input: serde_json::json!({"command": "cargo check"}), server: false },
            EventKind::ToolResult { tool_use_id: "t6".into(), content: serde_json::json!("ok"), is_error: false, structured: None },
            EventKind::Text { text: "Thanks, editing it now.".into() },
            EventKind::ToolUse { id: "m1".into(), name: "SendMessage".into(), input: serde_json::json!({
                "to": "uds:/tmp/cc-socks/25538.sock", "summary": "Ack session.rs handoff",
                "message": "Noted. session.rs is mine now; I'll message you before I touch daemon.rs.\n\nIf you need it back, say so and I'll stop at the next compile."}), server: false },
            EventKind::ToolResult { tool_use_id: "m1".into(), content: serde_json::json!("sent"), is_error: false, structured: None },
            EventKind::ToolUse { id: "m2".into(), name: "SendMessage".into(), input: serde_json::json!({
                "to": "uds:/tmp/cc-socks/10600.sock", "message": "Dev A reinstall is finished."}), server: false },
            EventKind::ToolResult { tool_use_id: "m2".into(), content: serde_json::json!("sent"), is_error: false, structured: None },
            EventKind::Done { cost_usd: Some(0.12) },
            EventKind::UserPrompt { text: "dọn build rồi chạy lại".into(), images: vec![], files: vec![], from: None },
            EventKind::ToolUse { id: "t3".into(), name: "TodoWrite".into(), input: serde_json::json!({"todos": [
                {"content": "Clean target", "activeForm": "Cleaning target", "status": "completed"},
                {"content": "Rebuild cove", "activeForm": "Rebuilding cove", "status": "in_progress"},
                {"content": "Check the window", "activeForm": "Checking the window", "status": "pending"}]}), server: false },
            EventKind::ToolResult { tool_use_id: "t3".into(), content: serde_json::json!("ok"), is_error: false, structured: None },
            EventKind::ToolUse { id: "t4".into(), name: "Read".into(), input: serde_json::json!({"file_path": "Cargo.toml"}), server: false },
            EventKind::ToolResult { tool_use_id: "t4".into(), content: serde_json::json!("[workspace]"), is_error: false, structured: None },
            EventKind::Text { text: "Two numbers:\n\n| profile | time |\n|---|---|\n| dev-app | 6 m 22 s |\n\n```bash\nscripts/cargo build --profile dev-app\n```\n".into() },
            EventKind::ToolUse { id: "t5".into(), name: "Bash".into(), input: serde_json::json!({"command": "rm -rf target"}), server: false },
            EventKind::PermissionRequested { request_id: cove_proto::RequestId("r1".into()), tool_use_id: Some("t5".into()), tool_name: "Bash".into(), input: serde_json::json!({"command": "rm -rf target"}), decision_reason: None, suggestions: None },
            EventKind::Thinking { text: "The build dir is 49 GB; deleting it frees the disk, then a full rebuild takes about six minutes.\n\nAsking first: a rebuild blocks the other sessions on this Mac.".into() },
            // A question still waiting for the user: only its question card shows, no "Claude asked" yet.
            EventKind::ToolUse { id: "q2".into(), name: "AskUserQuestion".into(), input: serde_json::json!({"questions": [
                {"question": "Rebuild now?", "header": "Rebuild", "multiSelect": false, "options": [
                    {"label": "Yes (Recommended)", "description": "Delete target and rebuild cove now. The rebuild takes about six minutes and blocks every other session on this Mac until it finishes."},
                    {"label": "Later", "description": "Keep the build dir; the disk stays full."}]},
                {"question": "Which crates should the rebuild include?", "header": "Crates", "multiSelect": true, "options": [
                    {"label": "cove", "description": "The desktop app."},
                    {"label": "cove-host", "description": "The host daemon; restarting it cuts every session mid-turn."},
                    {"label": "Every crate in the workspace, including cove-proto, cove-net and the integration test binaries", "description": "Slowest; rebuilds what the other two leave out."},
                    {"label": "None", "description": ""}]}]}), server: false },
            EventKind::QuestionRequested { request_id: cove_proto::RequestId("r2".into()), questions: serde_json::json!([
                {"question": "Rebuild now?", "header": "Rebuild", "multiSelect": false, "options": [
                    {"label": "Yes (Recommended)", "description": "Delete target and rebuild cove now. The rebuild takes about six minutes and blocks every other session on this Mac until it finishes."},
                    {"label": "Later", "description": "Keep the build dir; the disk stays full."}]},
                {"question": "Which crates should the rebuild include?", "header": "Crates", "multiSelect": true, "options": [
                    {"label": "cove", "description": "The desktop app."},
                    {"label": "cove-host", "description": "The host daemon; restarting it cuts every session mid-turn."},
                    {"label": "Every crate in the workspace, including cove-proto, cove-net and the integration test binaries", "description": "Slowest; rebuilds what the other two leave out."},
                    {"label": "None", "description": ""}]}]) },
            EventKind::StatusChanged { status: SessionStatus::WaitingForUser, account: None },
        ];
        let component = move || {
            let (events, session) = (events.clone(), session.clone());
            gui::component::once::component(move || {
                shadcn::install(cove_theme(), shadcn::VEGA);
                let app = start(
                    Some(PathBuf::from("/nonexistent/cove-mock.sock")),
                    Channel::DevA,
                    gui::devtools::Local::new(),
                );
                app.s.reopen.set(None);
                // A wide screenshot-shaped checkerboard: the shape that overflowed, its edges show any blur.
                let wide = image::RgbaImage::from_fn(2058, 252, |x, y| {
                    let v = if (x / 6 + y / 6) % 2 == 0 { 230 } else { 40 };
                    image::Rgba([v, v, v, 255])
                });
                let mut png = Vec::new();
                image::DynamicImage::ImageRgba8(wide)
                    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .unwrap();
                let shown = |fit| {
                    crate::attach_images::shown(
                        &base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png),
                        fit,
                    )
                    .unwrap()
                };
                let (sent, replied) = (
                    shown(crate::attach_images::SENT),
                    shown(crate::attach_images::REPLY),
                );
                app.s.images.update(|m| {
                    m.insert("wide".into(), Shot::Ready(sent));
                    m.insert("tool/t2/image/0".into(), Shot::Ready(replied.clone()));
                    m.insert(
                        format!("{}\n{}\nshots/wide.png", crate::net::THIS_MAC, session.0),
                        Shot::Ready(replied),
                    );
                });
                let mut t = Transcript::default();
                for (seq, kind) in (1..).zip(events.clone()) {
                    // Seven seconds apart, so a turn's footer shows how long it worked.
                    let secs = seq * 7;
                    t.apply(SessionEvent {
                        session: session.clone(),
                        seq,
                        at: format!("2026-12-16T10:{:02}:{:02}Z", secs / 60, secs % 60),
                        truncated: false,
                        kind,
                    });
                }
                let pane = app.s.pane;
                pane.open
                    .set(Some((crate::net::THIS_MAC.to_owned(), session.clone())));
                pane.transcript.update(|old| *old = t);
                pane.loaded.set(true);
                pane.attached
                    .set(vec![crate::attach_images::attach(&png, 0, 0).unwrap()]);
                pane.attached_files.set(vec![
                    crate::attach_files::AttachedFile {
                        id: 1,
                        name: "Cargo.toml".into(),
                        bytes: vec![0; 1_204],
                    },
                    crate::attach_files::AttachedFile {
                        id: 2,
                        name: "a-very-long-file-name-from-the-build-output.txt".into(),
                        bytes: vec![0; 3_400_000],
                    },
                ]);
                root(app)
            })
            .into_element()
        };
        let scenario = gui::app::Scenario::measuring(component, 1100, 1100, 2.0).unwrap();
        let mut session = gui::devtools::Session::new(scenario).unwrap();
        println!("{}", session.run("screenshot target/mock.png").unwrap());
        if let Ok(cmd) = std::env::var("COVE_MOCK_RUN") {
            for cmd in cmd.split(';') {
                println!("{}", session.run(cmd).unwrap_or_else(|e| e));
            }
        }
    }

    #[test]
    #[ignore = "development aid: writes a picture"]
    fn mock_archiving() {
        use cove_proto::{EventKind, SessionEvent, TitleSource};
        let component = || {
            gui::component::once::component(|| {
                shadcn::install(cove_theme(), shadcn::VEGA);
                let app = start(
                    Some(PathBuf::from("/nonexistent/cove-mock.sock")),
                    Channel::DevA,
                    gui::devtools::Local::new(),
                );
                app.s.reopen.set(None);
                let project = Project {
                    id: ProjectId("p1".into()),
                    name: "cove".into(),
                    path: "/Users/me/projects/cove".into(),
                    missing: false,
                };
                let info = |id: &str, title: &str, status| SessionInfo {
                    id: SessionId(id.into()),
                    project_id: project.id.clone(),
                    title: title.into(),
                    title_source: TitleSource::User,
                    created_at: "2026-12-17T09:00:00Z".into(),
                    status,
                    archived: false,
                    mode: PermissionMode::Default,
                    model: None,
                    effort: None,
                    shells: 0,
                    parent: None,
                };
                let mut host = HostView::new("mac".into(), "work-mac".into(), true);
                host.projects = vec![ProjectView {
                    project: project.clone(),
                    sessions: vec![
                        info(
                            "01A",
                            "Archive feels slow in the sidebar",
                            SessionStatus::Running,
                        ),
                        info(
                            "01B",
                            "Session recap in the Details tab",
                            SessionStatus::Idle,
                        ),
                        info("01C", "AI session titles", SessionStatus::WaitingForUser),
                    ],
                    terminals: vec![],
                }];
                app.s.hosts.set(vec![host]);
                let mut t = Transcript::default();
                for (seq, kind) in (1..).zip([
                    EventKind::UserPrompt {
                        text: "archive còn chậm, sidebar đổi sau cùng".into(),
                        images: vec![],
                        files: vec![],
                        from: None,
                    },
                    EventKind::Text {
                        text: "The host waits for the CLI to exit before it tells the window."
                            .into(),
                    },
                    EventKind::Done {
                        cost_usd: Some(0.31),
                    },
                ]) {
                    t.apply(SessionEvent {
                        session: SessionId("01A".into()),
                        seq,
                        at: format!("2026-12-17T09:00:{:02}Z", seq * 7),
                        truncated: false,
                        kind,
                    });
                }
                let pane = app.s.pane;
                pane.open.set(Some(("mac".into(), SessionId("01A".into()))));
                pane.transcript.update(|old| *old = t);
                pane.loaded.set(true);
                app.s.archiving.update(|a| {
                    a.insert(("mac".into(), SessionId("01A".into())));
                });
                root(app)
            })
            .into_element()
        };
        let scenario = gui::app::Scenario::measuring(component, 1100, 640, 2.0).unwrap();
        let mut session = gui::devtools::Session::new(scenario).unwrap();
        println!(
            "{}",
            session.run("screenshot target/mock-archiving.png").unwrap()
        );
    }

    #[test]
    #[ignore = "development aid: writes a picture"]
    fn mock_restart_host() {
        let component = || {
            gui::component::once::component(|| {
                shadcn::install(cove_theme(), shadcn::VEGA);
                let app = start(
                    Some(PathBuf::from("/nonexistent/cove-mock.sock")),
                    Channel::DevA,
                    gui::devtools::Local::new(),
                );
                app.s.reopen.set(None);
                app.s.hosts.set(vec![
                    HostView::new("mac".into(), "work-mac".into(), true),
                    HostView::new("mini".into(), "mini-host".into(), false),
                ]);
                app.s.statuses.update(|m| {
                    m.insert(("mac".into(), "01A".into()), SessionStatus::Running);
                    m.insert(("mac".into(), "01B".into()), SessionStatus::WaitingForUser);
                    m.insert(("mac".into(), "01C".into()), SessionStatus::Running);
                    m.insert(("mac".into(), "01D".into()), SessionStatus::Idle);
                });
                root(app)
            })
            .into_element()
        };
        let scenario = gui::app::Scenario::measuring(component, 1100, 700, 2.0).unwrap();
        let mut session = gui::devtools::Session::new(scenario).unwrap();
        for step in [
            "hover \"work-mac\"",
            "click #host-menu",
            "screenshot target/mock-restart-menu.png",
            "click \"Restart host…\"",
            "screenshot target/mock-restart-dialog.png",
        ] {
            println!(
                "> {step}\n{}",
                session.run(step).unwrap_or_else(|e| format!("error: {e}"))
            );
        }
    }

    /// A host's Settings page with its restart setting: `cargo test -p cove mock_host_settings -- --ignored`.
    #[test]
    #[ignore = "development aid: writes a picture"]
    fn mock_host_settings() {
        let component = || {
            gui::component::once::component(|| {
                shadcn::install(cove_theme(), shadcn::VEGA);
                let app = start(
                    Some(PathBuf::from("/nonexistent/cove-mock.sock")),
                    Channel::DevA,
                    gui::devtools::Local::new(),
                );
                app.s.reopen.set(None);
                let mut h = HostView::new("studio".into(), "studio-mac".into(), true);
                h.settings = Some(cove_proto::HostSettings::default());
                app.s.hosts.set(vec![h]);
                app.s.settings_open.set(true);
                root(app)
            })
            .into_element()
        };
        let scenario = gui::app::Scenario::measuring(component, 1100, 700, 2.0).unwrap();
        let mut session = gui::devtools::Session::new(scenario).unwrap();
        for step in [
            "click \"Manage\"",
            "screenshot target/mock-host-settings.png",
        ] {
            println!(
                "> {step}\n{}",
                session.run(step).unwrap_or_else(|e| format!("error: {e}"))
            );
        }
    }

    /// The Open from Claude Code dialog over the window, with long titles and folders:
    /// `cargo test -p cove mock_open_from_claude_code -- --ignored`.
    #[test]
    #[ignore = "development aid: writes a picture"]
    fn mock_open_from_claude_code() {
        use cove_proto::{ClaudeCodeProcess, ClaudeCodeSession, ClaudeCodeState, ProcessInfo};
        let proc = |pid, name: &str| ProcessInfo {
            pid,
            depth: 1,
            name: name.into(),
            args: String::new(),
            cpu_percent: 0.0,
            memory_bytes: 0,
            running_secs: 0,
        };
        let cc = |id: &str, cwd: &str, title: &str, running: Option<ClaudeCodeState>, in_cove: bool| {
            ClaudeCodeSession {
                claude_session: id.into(),
                missing: cwd.starts_with("/private/"),
                cwd: cwd.into(),
                title: title.into(),
                updated_at: "2026-12-17T09:00:00Z".into(),
                project: None,
                in_cove: in_cove.then(|| SessionId("01X".into())),
                running: running.map(|state| ClaudeCodeProcess {
                    pid: 1,
                    state,
                    entrypoint: Some("cli".into()),
                    version: Some("2.1.348".into()),
                    children: vec![proc(2, "zsh"), proc(3, "npm"), proc(4, "node")],
                }),
            }
        };
        let long = "hiện tại tôi đã làm nhiều sesison, giờ tôi mất kết nối tụi nói rồi, ý là tôi không còn catchup được, bạn kiểm tra giúp tôi xem tụi nó đang bị block cái gì, chờ gì";
        let list = vec![
            cc("a", "/Users/me/projects/cove", long, Some(ClaudeCodeState::Working), false),
            cc("b", "/Users/me/projects/cove", "Fix the sidebar scroll jump", Some(ClaudeCodeState::Idle), false),
            cc("c", "/Users/me/projects/cove", long, Some(ClaudeCodeState::Idle), true),
            cc("d", "/private/var/folders/xy/abcdefghij0123456789klmnopq/T/.tmpAbCdEf/a/very/deep/folder/that/goes/on", long, None, false),
        ];
        let component = move || {
            let list = list.clone();
            gui::component::once::component(move || {
                shadcn::install(cove_theme(), shadcn::VEGA);
                let app = start(
                    Some(PathBuf::from("/nonexistent/cove-mock.sock")),
                    Channel::DevA,
                    gui::devtools::Local::new(),
                );
                app.s.reopen.set(None);
                app.s.cc_host.set(Some("mac".into()));
                app.s.cc_list.set(Some(Ok((list.clone(), 601))));
                app.s.cc_open.set(true);
                root(app)
            })
            .into_element()
        };
        let scenario = gui::app::Scenario::measuring(component, 1280, 800, 2.0).unwrap();
        let mut session = gui::devtools::Session::new(scenario).unwrap();
        println!(
            "{}",
            session
                .run("screenshot target/mock-open-from-claude-code.png")
                .unwrap()
        );
    }

    #[test]
    #[ignore = "development aid: writes a picture"]
    fn mock_agent_pane() {
        use cove_proto::{EventKind, SessionEvent, TaskInfo, TaskKind};
        let session = SessionId("mock".into());
        let sub = |kind: EventKind| EventKind::Subagent {
            parent_tool_use_id: "agent1".into(),
            event: Box::new(kind),
        };
        let tool = |id: &str, name: &str, input: serde_json::Value| {
            sub(EventKind::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
                server: false,
            })
        };
        let done = |id: &str| {
            sub(EventKind::ToolResult {
                tool_use_id: id.into(),
                content: serde_json::json!("ok"),
                is_error: false,
                structured: None,
            })
        };
        let task = TaskInfo {
            id: "a3d79ab66f8040616".into(),
            description: "Fix cove UI bugs 1-3".into(),
            status: "running".into(),
            kind: TaskKind::Agent,
            tool_use_id: Some("agent1".into()),
        };
        let mut events = vec![
            EventKind::UserPrompt { text: "sửa 3 bug UI giúp tao".into(), images: vec![], files: vec![], from: None },
            EventKind::ToolUse { id: "bg1".into(), name: "Bash".into(), server: false,
                input: serde_json::json!({"command": "apt-get install -y luarocks >/dev/null 2>&1", "run_in_background": true}) },
            EventKind::ToolResult { tool_use_id: "bg1".into(), content: serde_json::json!("Command running in background"), is_error: false, structured: None },
            EventKind::ToolUse { id: "agent1".into(), name: "Agent".into(), server: false, input: serde_json::json!({
                "description": "Fix cove UI bugs 1-3", "subagent_type": "general-purpose", "run_in_background": true, "model": "haiku",
                "prompt": "Fix the three UI bugs in crates/cove: the empty-state title wraps, the session row count is off by one, and the side panel loses its width on reopen. Verify each in Dev A with devtools."})},
            EventKind::BackgroundTasks { tasks: vec![task] },
            EventKind::ToolResult { tool_use_id: "agent1".into(), is_error: false, structured: None,
                content: serde_json::json!("Async agent launched successfully.\nagentId: a3d79ab66f8040616 (internal ID)") },
            EventKind::Text { text: "Started a background agent on the three bugs.".into() },
            EventKind::Done { cost_usd: Some(0.42) },
            sub(EventKind::Thinking { text: "Reading the project rules first.".into() }),
            tool("s1", "Bash", serde_json::json!({"command": "cat AGENTS.md | head -150"})), done("s1"),
            tool("s2", "Read", serde_json::json!({"file_path": "/tmp/a-split2.png"})), done("s2"),
            tool("s3", "Bash", serde_json::json!({"command": "rg -n \"Start a session\" crates/cove/src"})), done("s3"),
            sub(EventKind::Text { text: "Bug 1 is in `conversation.rs`: the title has no `min_width(0)`. Now the side panel layout in `chat.rs`.".into() }),
            tool("s4", "Read", serde_json::json!({"file_path": "crates/cove/src/chat.rs"})), done("s4"),
            tool("s5", "Bash", serde_json::json!({"command": "scripts/cargo check -p cove"})),
        ];
        let finished = std::env::var("COVE_MOCK_FINISHED").is_ok();
        if finished {
            events.extend([
                done("s5"),
                sub(EventKind::Text { text: "All three are fixed and checked in Dev A:\n\n1. Title wraps at word ends.\n2. The row count matches.\n3. The panel keeps its width.".into() }),
                EventKind::BackgroundTasks { tasks: vec![] },
                EventKind::Done { cost_usd: None },
                EventKind::UserPrompt { text: "Send this message to background agent a3d79ab66f8040616 with the SendMessage tool, word for word, and do nothing else:\n\nAlso check the dark theme.".into(), images: vec![], files: vec![], from: None },
                EventKind::ToolUse { id: "send1".into(), name: "SendMessage".into(), server: false,
                    input: serde_json::json!({"to": "a3d79ab66f8040616", "message": "Also check the dark theme."}) },
                EventKind::ToolResult { tool_use_id: "send1".into(), content: serde_json::json!("Resuming agent"), is_error: false, structured: None },
                EventKind::Text { text: "Sent.".into() },
                EventKind::Done { cost_usd: None },
                sub(EventKind::Text { text: "Dark theme checked: all three look right there too.".into() }),
            ]);
        }
        let component = move || {
            let (events, session) = (events.clone(), session.clone());
            gui::component::once::component(move || {
                shadcn::install(cove_theme(), shadcn::VEGA);
                let app = start(
                    Some(PathBuf::from("/nonexistent/cove-mock.sock")),
                    Channel::DevA,
                    gui::devtools::Local::new(),
                );
                app.s.reopen.set(None);
                let mut t = Transcript::default();
                for (seq, kind) in (1..).zip(events.clone()) {
                    let secs = seq * 7;
                    t.apply(SessionEvent {
                        session: session.clone(),
                        seq,
                        at: format!("2026-12-16T10:{:02}:{:02}Z", secs / 60, secs % 60),
                        truncated: false,
                        kind,
                    });
                }
                let pane = app.s.pane;
                pane.open
                    .set(Some((crate::net::THIS_MAC.to_owned(), session.clone())));
                pane.transcript.update(|old| *old = t);
                pane.loaded.set(true);
                let at = pane.open.get_untracked();
                pane.side.update(|s| {
                    s.open(at.as_ref(), crate::side_tabs::SideTab::Context);
                    s.open(at.as_ref(), crate::side_tabs::SideTab::Tasks);
                    s.open(at.as_ref(), crate::side_tabs::SideTab::Processes);
                });
                crate::side_tabs::open_agent(pane, "agent1".into());
                pane.context_detail.set(Some(Ok(mock_context())));
                pane.processes.set(Some(Ok(mock_processes())));
                root(app)
            })
            .into_element()
        };
        // COVE_MOCK_WIDTH: a wider window, for a wider side panel.
        let width = std::env::var("COVE_MOCK_WIDTH")
            .ok()
            .and_then(|w| w.parse().ok())
            .unwrap_or(1280);
        let scenario = gui::app::Scenario::measuring(component, width, 820, 2.0).unwrap();
        let mut session = gui::devtools::Session::new(scenario).unwrap();
        let name = if finished { "finished" } else { "running" };
        println!(
            "{}",
            session
                .run(&format!("screenshot target/mock-agent-{name}.png"))
                .unwrap()
        );
        for (tab, shot) in [
            ("side-tasks", "tasks"),
            ("side-context", "context"),
            ("side-details", "details"),
        ] {
            println!("{}", session.run(&format!("click #{tab}")).unwrap());
            println!(
                "{}",
                session
                    .run(&format!("screenshot target/real-side-{shot}-{name}.png"))
                    .unwrap()
            );
        }
        for step in [
            "click #side-context",
            "click Skills",
            "click Memory files",
            "click #context-more",
            "screenshot target/real-side-context-open.png",
            "click #side-details",
        ] {
            println!("{}", session.run(step).unwrap());
        }
        for step in [
            "click #side-processes",
            "screenshot target/real-side-processes.png",
            "rclick build-script-build",
            "screenshot target/real-side-processes-menu.png",
            "key Escape",
            "click #side-details",
        ] {
            println!("{}", session.run(step).unwrap());
        }
        for step in [
            "click #side-details",
            "screenshot target/real-side-closed.png",
            "click #side-agent",
            "screenshot target/real-side-reopened.png",
        ] {
            println!("{}", session.run(step).unwrap_or_else(|e| e));
        }
    }

    /// A context window as a host might count it, for the panel's pictures.
    fn mock_context() -> cove_proto::ContextDetail {
        use cove_proto::{ContextCategory, ContextItem};
        let cat = |id: &str, name: &str, tokens: u64, items: Vec<ContextItem>| ContextCategory {
            id: id.into(),
            name: name.into(),
            tokens,
            items,
        };
        let item = |name: &str, detail: &str, tokens: u64| ContextItem {
            name: name.into(),
            detail: detail.into(),
            tokens,
        };
        let skills = (0..14)
            .map(|i| {
                item(
                    &format!("skill-{i}"),
                    &format!("~/.claude/skills/skill-{i}/SKILL.md · User"),
                    400 - i * 20,
                )
            })
            .collect();
        cove_proto::ContextDetail {
            model: Some("claude-opus-5-5".into()),
            used: 38_200,
            window: 1_000_000,
            autocompact_buffer: 33_000,
            every_request: vec![
                cat("system_prompt", "System prompt", 2_700, vec![]),
                cat("system_tools", "Built-in tools", 11_700, vec![]),
                cat(
                    "memory_files",
                    "Memory files",
                    7_400,
                    vec![item("CLAUDE.md", "~/.claude/CLAUDE.md · User", 7_400)],
                ),
                cat("skills", "Skills", 14_500, skills),
                cat("custom_agents", "Custom agents", 241, vec![]),
                cat("mcp_tools", "MCP tools", 0, vec![]),
            ],
            conversation: vec![
                cat("user_messages", "Your prompts", 400, vec![]),
                cat(
                    "attachments",
                    "Attachments",
                    1_400,
                    vec![
                        item("hook_success", "", 1_000),
                        item("hook_additional_context", "", 400),
                    ],
                ),
            ],
            not_loaded: vec![cat("deferred_tools", "Deferred tools", 18_600, vec![])],
        }
    }

    /// A CLI with a build four levels under it, for the panel's pictures.
    fn mock_processes() -> cove_proto::SessionProcesses {
        let p = |pid: u32, depth: u8, name: &str, args: &str, cpu: f32, mb: u64, secs: u64| {
            cove_proto::ProcessInfo {
                pid,
                depth,
                name: name.into(),
                args: args.into(),
                cpu_percent: cpu,
                memory_bytes: mb * 1024 * 1024,
                running_secs: secs,
            }
        };
        cove_proto::SessionProcesses {
            processes: vec![
                p(
                    99290,
                    0,
                    "claude",
                    "--output-format stream-json --resume 01M9abc",
                    0.4,
                    171,
                    4_440,
                ),
                p(99355, 1, "memory", "mcp", 0.0, 14, 4_440),
                p(99361, 1, "node", "paseo-mcp/dist/index.js", 0.0, 19, 4_440),
                p(
                    10422,
                    1,
                    "zsh",
                    "-c source ~/.zshrc && cargo build",
                    0.0,
                    3,
                    27,
                ),
                p(10431, 2, "cargo", "build -p cove", 4.0, 139, 27),
                p(
                    10502,
                    3,
                    "rustc",
                    "--crate-name cove --edition=2024",
                    60.0,
                    333,
                    20,
                ),
                p(10510, 3, "build-script-build", "", 1.1, 4, 11),
                p(
                    10533,
                    4,
                    "cc",
                    "-O3 -ffunction-sections -fdata-sections",
                    0.0,
                    8,
                    0,
                ),
            ],
        }
    }
}
