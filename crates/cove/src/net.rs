//! Background networking: the client's Tailscale node and one reconnecting connection per host, on a tokio
//! runtime in its own thread. The UI sends [`Cmd`]s and hears [`Note`]s.
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cove_net::{AuthState, Dialer, Node, Resilient};

use crate::hosts::{Channel, THIS_MAC};
use cove_proto::{
    AttachFrom, ControlPush, ImageId, ImageInput, PermissionMode, Project, ProjectId, Request,
    Response, SessionEvent, SessionId, SessionInfo, SessionLive,
};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

/// Turns of history fetched on open and per "load earlier".
const TURNS: u32 = 20;

/// What the UI asks of the network.
#[derive(Debug)]
pub enum Cmd {
    AddHost(String),
    /// Stop reaching a host the user removed.
    RemoveHost(String),
    CreateProject {
        host: String,
        name: String,
        path: String,
        create_dir: bool,
    },
    CreateSession {
        host: String,
        project: ProjectId,
        mode: PermissionMode,
    },
    /// Stream this session's events (the last turns first), alongside the other open sessions' streams.
    Open {
        host: String,
        session: SessionId,
    },
    /// Stop streaming this session's events: no pane shows it any more.
    Close {
        host: String,
        session: SessionId,
    },
    LoadBefore {
        host: String,
        session: SessionId,
        before_seq: u64,
    },
    /// Sub-folders of `path` on the host (its home and the recent folders when `None`), for the project picker.
    ListFolders {
        host: String,
        path: Option<String>,
    },
    /// The bytes of an image a user message carries.
    GetImage {
        host: String,
        session: SessionId,
        image: ImageId,
    },
    /// A prompt; when it is not delivered the UI hears `Note::Undelivered` with all of it, to offer a retry.
    Prompt {
        host: String,
        session: SessionId,
        text: String,
        images: Vec<ImageInput>,
    },
    /// List the host's projects and their sessions again (a project the UI does not know appeared).
    Refresh {
        host: String,
    },
    /// Delete a project with its sessions; the host refuses while a turn runs in it.
    DeleteProject {
        host: String,
        project: ProjectId,
    },
    /// A request answered by `Ok` or an error: interrupt, answers, mode.
    Send {
        host: String,
        req: Request,
    },
    /// Copy account tokens between the connected hosts of each pool group now, and tell the outcome.
    SyncAccounts,
}

/// The client node's sign-in state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignIn {
    Starting(String),
    NeedsLogin {
        node: String,
        url: String,
    },
    Authorized(String),
    /// A local host through its unix socket: no Tailscale node.
    Local,
    Failed(String),
}

/// What the network tells the UI.
#[derive(Debug)]
pub enum Note {
    SignIn(SignIn),
    Pool {
        host: String,
        label: String,
        platform: String,
        accounts: Vec<crate::account_pool::Seat>,
    },
    Connected {
        host: String,
        up: bool,
    },
    Projects {
        host: String,
        projects: Vec<Project>,
    },
    Sessions {
        host: String,
        project: ProjectId,
        sessions: Vec<SessionInfo>,
    },
    /// A refresh listed every project of `host` and their sessions.
    Listed {
        host: String,
    },
    /// A `ControlPush::StatusChanged`, whole: the notification rules read all of it.
    Status {
        host: String,
        push: ControlPush,
    },
    /// The answer to `CreateProject`: the host's error text, or none when it was made.
    ProjectCreated {
        host: String,
        error: Option<String>,
    },
    SessionCreated {
        host: String,
        session: SessionInfo,
    },
    /// A session's permission mode changed on its host.
    Mode {
        host: String,
        session: SessionId,
        mode: PermissionMode,
    },
    /// A session's live state (queue, model, branch, context, changes) on its host.
    Live {
        host: String,
        session: SessionId,
        live: SessionLive,
    },
    Event {
        host: String,
        ev: SessionEvent,
    },
    /// The last turns of a session just opened, all at once; live events follow as `Event`s.
    Opened {
        host: String,
        session: SessionId,
        events: Vec<SessionEvent>,
    },
    Older {
        host: String,
        session: SessionId,
        events: Vec<SessionEvent>,
    },
    /// The answer to `ListFolders`.
    Folders {
        host: String,
        listing: Result<Folders, String>,
    },
    /// The answer to `GetImage`, decoded for display.
    Image {
        image: ImageId,
        shown: Result<gui::ImageSource, String>,
    },
    /// A prompt that did not reach the host, and why.
    Undelivered {
        host: String,
        session: SessionId,
        text: String,
        images: Vec<ImageInput>,
        error: String,
    },
    /// The host deleted the project.
    ProjectDeleted {
        host: String,
        project: ProjectId,
    },
    /// The cove hosts the tailnet lists now (`crate::discover`); each is reached like an added host.
    Discovered {
        hosts: Vec<String>,
    },
    /// A request failed; the text says which and why.
    Failed(String),
    /// The outcome of a manual account sync.
    Synced(String),
}

/// A folder on a host and what the picker shows of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    pub path: String,
    pub parent: Option<String>,
    pub folders: Vec<String>,
    pub recent: Vec<String>,
}

type Notify = Arc<dyn Fn(Note) + Send + Sync>;

/// Starts the network thread. The host on this Mac is always reached through its unix socket, as
/// `THIS_MAC`; `hosts` are reached over Tailscale. `local` replaces the socket path and turns Tailscale off
/// (development and tests). `channel` picks this app's own Tailscale node.
pub fn start(
    local: Option<PathBuf>,
    channel: Channel,
    hosts: Vec<String>,
    rx: mpsc::UnboundedReceiver<Cmd>,
    notify: impl Fn(Note) + Send + Sync + 'static,
) {
    let notify: Notify = Arc::new(notify);
    let n = notify.clone();
    let spawned = std::thread::Builder::new()
        .name("cove-net".into())
        .spawn(move || {
            match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt.block_on(run(local, channel, hosts, rx, n)),
                Err(e) => n(Note::SignIn(SignIn::Failed(format!(
                    "network runtime: {e}"
                )))),
            }
        });
    if let Err(e) = spawned {
        notify(Note::SignIn(SignIn::Failed(format!("network thread: {e}"))));
    }
}

type Counts = BTreeMap<String, u32>;
struct PoolSnapshot {
    at: std::time::Instant,
    counts: Counts,
    group: Option<String>,
    seats: Vec<String>,
}
type Pools = Arc<std::sync::Mutex<HashMap<String, PoolSnapshot>>>;

struct Net {
    production: bool,
    pools: Pools,
    listeners: HashMap<String, JoinHandle<()>>,
    notify: Notify,
    hosts: HashMap<String, Resilient>,
    /// The event stream of each open session, by (host, session id).
    attached: HashMap<(String, String), JoinHandle<()>>,
    /// The account token sync in progress, if any.
    account_sync: Option<JoinHandle<()>>,
}

async fn run(
    local: Option<PathBuf>,
    channel: Channel,
    hosts: Vec<String>,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    notify: Notify,
) {
    let production = local.is_none();
    let mut net = Net {
        production,
        pools: Pools::default(),
        listeners: HashMap::new(),
        notify: notify.clone(),
        hosts: HashMap::new(),
        attached: HashMap::new(),
        account_sync: None,
    };
    // Tailnet hosts wait here until this Mac's node is signed in; the host on this Mac does not.
    let mut waiting: Vec<String> = hosts.into_iter().filter(|h| h != THIS_MAC).collect();
    let (node_tx, mut node_rx) = mpsc::unbounded_channel::<Arc<Node>>();
    let (found_tx, mut found_rx) = mpsc::unbounded_channel::<Vec<String>>();
    match local {
        Some(socket) => {
            notify(Note::SignIn(SignIn::Local));
            net.connect(THIS_MAC, Dialer::Unix(socket));
            waiting.clear();
        }
        None => {
            net.connect(
                THIS_MAC,
                Dialer::Unix(cove_net::host_socket(&cove_net::default_host_dir())),
            );
            let n = notify.clone();
            tokio::spawn(async move {
                if let Some(node) = sign_in(&n, channel).await {
                    let _ = node_tx.send(node);
                }
            });
            tokio::spawn(discover(found_tx));
        }
    }
    let mut node: Option<Arc<Node>> = None;
    let mut account_tick = tokio::time::interval(ACCOUNT_SYNC_EVERY);
    loop {
        tokio::select! {
            _ = account_tick.tick() => net.sync_accounts(false),
            Some(Cmd::SyncAccounts) = async { None }, if false => {}
            cmd = rx.recv() => match cmd {
                None => return,
                Some(Cmd::AddHost(h)) => add(&mut net, &mut waiting, node.as_ref(), h),
                Some(Cmd::RemoveHost(h)) => {
                    net.hosts.remove(&h);
                    if let Some(task) = net.listeners.remove(&h) { task.abort(); }
                    net.attached.retain(|(host, _), stream| { let keep = *host != h; if !keep { stream.abort(); } keep });
                    net.pools.lock().unwrap_or_else(|e| e.into_inner()).remove(&h);
                    waiting.retain(|w| *w != h);
                }
                Some(cmd) => net.handle(cmd),
            },
            Some(found) = found_rx.recv() => {
                for h in &found {
                    add(&mut net, &mut waiting, node.as_ref(), h.clone());
                }
                notify(Note::Discovered { hosts: found });
            }
            Some(n) = node_rx.recv() => {
                for h in waiting.drain(..) {
                    net.connect(&h, Dialer::Tailnet(n.clone(), h.clone()));
                }
                node = Some(n);
            }
        }
    }
}

/// Reaches host `h` once: now when this Mac's node is signed in, else once it is.
fn add(net: &mut Net, waiting: &mut Vec<String>, node: Option<&Arc<Node>>, h: String) {
    if net.hosts.contains_key(&h) || h == THIS_MAC || waiting.contains(&h) {
        return;
    }
    match node {
        Some(n) => net.connect(&h, Dialer::Tailnet(n.clone(), h.clone())),
        None => waiting.push(h),
    }
}

/// Every minute, the cove hosts the system Tailscale lists, sent when they differ from the last sent. Without a
/// working Tailscale CLI it finds none and says so only in the debug log.
async fn discover(found: mpsc::UnboundedSender<Vec<String>>) {
    let mut last: Option<Vec<String>> = None;
    loop {
        let listed = tokio::task::spawn_blocking(|| {
            crate::discover::status_json().and_then(|s| crate::discover::cove_hosts(&s))
        })
        .await;
        match listed {
            Ok(Ok(hosts)) if last.as_ref() != Some(&hosts) => {
                tracing::debug!(?hosts, "cove hosts on the tailnet");
                if found.send(hosts.clone()).is_err() {
                    return;
                }
                last = Some(hosts);
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::debug!(%e, "host discovery is off"),
            Err(e) => tracing::debug!(%e, "host discovery stopped"),
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

/// Starts the node and waits until it is signed in, telling the UI the sign-in URL meanwhile.
async fn sign_in(notify: &Notify, channel: Channel) -> Option<Arc<Node>> {
    let name = channel.node_name(crate::present::client_node_name(&machine_name()));
    notify(Note::SignIn(SignIn::Starting(name.clone())));
    let node = match Node::start(&channel.node_dir(), &name, None).await {
        Ok(n) => Arc::new(n),
        Err(e) => {
            notify(Note::SignIn(SignIn::Failed(format!(
                "starting {name}: {e}"
            ))));
            return None;
        }
    };
    let mut shown: Option<String> = None;
    loop {
        match node.auth_state().await {
            Ok(AuthState::Authorized) => break,
            Ok(AuthState::NeedsLogin(url)) => {
                let url = url.to_string();
                if shown.as_ref() != Some(&url) {
                    notify(Note::SignIn(SignIn::NeedsLogin {
                        node: name.clone(),
                        url: url.clone(),
                    }));
                    shown = Some(url);
                }
            }
            Err(e) => notify(Note::SignIn(SignIn::Failed(format!("{name}: {e}")))),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    notify(Note::SignIn(SignIn::Authorized(name)));
    Some(node)
}

/// This Mac's local host name (`scutil --get LocalHostName`), else `hostname -s`.
fn machine_name() -> String {
    let out = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    out("scutil", &["--get", "LocalHostName"])
        .or_else(|| out("hostname", &["-s"]))
        .unwrap_or_else(|| "mac".to_owned())
}

impl Net {
    fn connect(&mut self, host: &str, dialer: Dialer) {
        let r = Resilient::start(dialer);
        self.hosts.insert(host.to_owned(), r.clone());
        let (h, notify) = (host.to_owned(), self.notify.clone());
        let mut connected = r.connected();
        let lister = r.clone();
        let pools = self.pools.clone();
        let production = self.production;
        let listener = tokio::spawn(async move {
            loop {
                let up = connected.borrow_and_update().is_some();
                notify(Note::Connected {
                    host: h.clone(),
                    up,
                });
                let supported = up && list_host(&lister, &h, &notify).await;
                if supported {
                    tokio::select! {
                        _ = share_pool(&lister, &h, &notify, &pools, production) => return,
                        change = connected.changed() => if change.is_err() { return; },
                    }
                    pools.lock().unwrap_or_else(|e| e.into_inner()).remove(&h);
                } else if connected.changed().await.is_err() {
                    return;
                }
            }
        });
        self.listeners.insert(host.to_owned(), listener);
        let (h, notify) = (host.to_owned(), self.notify.clone());
        let mut pushes = r.pushes();
        tokio::spawn(async move {
            loop {
                match pushes.recv().await {
                    Ok(ControlPush::SessionsChanged { project }) => {
                        list_sessions(&r, &h, project, &notify).await
                    }
                    Ok(push @ ControlPush::StatusChanged { .. }) => notify(Note::Status {
                        host: h.clone(),
                        push,
                    }),
                    Ok(ControlPush::ModeChanged { session, mode, .. }) => notify(Note::Mode {
                        host: h.clone(),
                        session,
                        mode,
                    }),
                    Ok(ControlPush::Live { session, live, .. }) => notify(Note::Live {
                        host: h.clone(),
                        session,
                        live,
                    }),
                    Err(broadcast::error::RecvError::Lagged(_)) => refresh(&r, &h, &notify).await,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
    }

    fn handle(&mut self, cmd: Cmd) {
        if let Cmd::Close { host, session } = &cmd {
            if let Some(stream) = self.attached.remove(&(host.clone(), session.0.clone())) {
                stream.abort();
            }
            return;
        }
        let host = match &cmd {
            Cmd::AddHost(h) | Cmd::RemoveHost(h) => h,
            Cmd::CreateProject { host, .. }
            | Cmd::CreateSession { host, .. }
            | Cmd::Open { host, .. }
            | Cmd::Close { host, .. }
            | Cmd::LoadBefore { host, .. }
            | Cmd::ListFolders { host, .. }
            | Cmd::GetImage { host, .. }
            | Cmd::Prompt { host, .. }
            | Cmd::DeleteProject { host, .. }
            | Cmd::Refresh { host }
            | Cmd::Send { host, .. } => host,
            Cmd::SyncAccounts => return,
        }
        .clone();
        let Some(r) = self.hosts.get(&host).cloned() else {
            (self.notify)(Note::Failed(format!("{host}: not a known host")));
            return;
        };
        let notify = self.notify.clone();
        match cmd {
            Cmd::AddHost(_) | Cmd::RemoveHost(_) | Cmd::Close { .. } | Cmd::SyncAccounts => {}
            Cmd::CreateProject {
                name,
                path,
                create_dir,
                ..
            } => {
                tokio::spawn(async move {
                    let error = r
                        .call(Request::CreateProject {
                            name,
                            path,
                            create_dir,
                        })
                        .await
                        .err()
                        .map(|e| e.to_string());
                    let made = error.is_none();
                    notify(Note::ProjectCreated {
                        host: host.clone(),
                        error,
                    });
                    if made {
                        refresh(&r, &host, &notify).await;
                    }
                });
            }
            Cmd::CreateSession { project, mode, .. } => {
                tokio::spawn(async move {
                    match r
                        .call(Request::CreateSession {
                            project: project.clone(),
                            title: None,
                            mode,
                        })
                        .await
                    {
                        Ok(Response::Session { session }) => {
                            notify(Note::SessionCreated {
                                host: host.clone(),
                                session,
                            });
                            list_sessions(&r, &host, project, &notify).await;
                        }
                        Ok(other) => {
                            notify(Note::Failed(format!("{host}: unexpected reply {other:?}")))
                        }
                        Err(e) => notify(Note::Failed(format!("{host}: new session: {e}"))),
                    }
                });
            }
            Cmd::Open { session, .. } => {
                let key = (host.clone(), session.0.clone());
                if let Some(old) = self.attached.remove(&key) {
                    old.abort();
                }
                let stream = tokio::spawn(async move {
                    // The history in one reply, so the window draws it in one frame; then the live events after it.
                    let req = Request::LoadBefore {
                        session: session.clone(),
                        before_seq: u64::MAX,
                        turns: TURNS,
                    };
                    let from = match r.call(req).await {
                        Ok(Response::Events { events }) => {
                            let next = events.last().map_or(1, |e| e.seq.saturating_add(1));
                            notify(Note::Opened {
                                host: host.clone(),
                                session: session.clone(),
                                events,
                            });
                            AttachFrom::Seq { seq: next }
                        }
                        Ok(other) => {
                            notify(Note::Failed(format!("{host}: unexpected reply {other:?}")));
                            notify(Note::Opened {
                                host: host.clone(),
                                session: session.clone(),
                                events: vec![],
                            });
                            AttachFrom::Tail { turns: TURNS }
                        }
                        Err(e) => {
                            notify(Note::Failed(format!("{host}: history: {e}")));
                            notify(Note::Opened {
                                host: host.clone(),
                                session: session.clone(),
                                events: vec![],
                            });
                            AttachFrom::Tail { turns: TURNS }
                        }
                    };
                    let mut events = r.attach(session, from);
                    while let Some(ev) = events.recv().await {
                        notify(Note::Event {
                            host: host.clone(),
                            ev,
                        });
                    }
                });
                self.attached.insert(key, stream);
            }
            Cmd::LoadBefore {
                session,
                before_seq,
                ..
            } => {
                tokio::spawn(async move {
                    let req = Request::LoadBefore {
                        session: session.clone(),
                        before_seq,
                        turns: TURNS,
                    };
                    match r.call(req).await {
                        Ok(Response::Events { events }) => notify(Note::Older {
                            host,
                            session,
                            events,
                        }),
                        Ok(other) => {
                            notify(Note::Failed(format!("{host}: unexpected reply {other:?}")))
                        }
                        Err(e) => {
                            notify(Note::Failed(format!("{host}: earlier history: {e}")));
                            notify(Note::Older {
                                host,
                                session,
                                events: vec![],
                            });
                        }
                    }
                });
            }
            Cmd::ListFolders { path, .. } => {
                tokio::spawn(async move {
                    let listing = match r.call(Request::ListFolders { path }).await {
                        Ok(Response::Folders {
                            path,
                            parent,
                            folders,
                            recent,
                        }) => Ok(Folders {
                            path,
                            parent,
                            folders,
                            recent,
                        }),
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(e) => Err(e.to_string()),
                    };
                    notify(Note::Folders { host, listing });
                });
            }
            Cmd::GetImage { session, image, .. } => {
                tokio::spawn(async move {
                    let shown = match r
                        .call(Request::GetImage {
                            session,
                            image: image.clone(),
                        })
                        .await
                    {
                        Ok(Response::Image { data_base64, .. }) => {
                            crate::attach_images::shown(&data_base64)
                        }
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(e) => Err(e.to_string()),
                    };
                    notify(Note::Image { image, shown });
                });
            }
            Cmd::Prompt {
                session,
                text,
                images,
                ..
            } => {
                tokio::spawn(async move {
                    let req = Request::Prompt {
                        session: session.clone(),
                        text: text.clone(),
                        images: images.clone(),
                    };
                    if let Err(e) = r.call(req).await {
                        notify(Note::Undelivered {
                            host,
                            session,
                            text,
                            images,
                            error: e.to_string(),
                        });
                    }
                });
            }
            Cmd::Refresh { .. } => {
                tokio::spawn(async move { refresh(&r, &host, &notify).await });
            }
            Cmd::DeleteProject { project, .. } => {
                tokio::spawn(async move {
                    match r
                        .call(Request::DeleteProject {
                            project: project.clone(),
                        })
                        .await
                    {
                        Ok(_) => {
                            notify(Note::ProjectDeleted {
                                host: host.clone(),
                                project,
                            });
                            refresh(&r, &host, &notify).await;
                        }
                        Err(e) => notify(Note::Failed(format!("{host}: delete project: {e}"))),
                    }
                });
            }
            Cmd::Send { req, .. } => {
                tokio::spawn(async move {
                    if let Err(e) = r.call(req).await {
                        notify(Note::Failed(format!("{host}: {e}")));
                    }
                });
            }
        }
    }
}

/// How often the hosts of a pool group exchange account tokens on their own.
const ACCOUNT_SYNC_EVERY: Duration = Duration::from_secs(60);

impl Net {
    /// Starts an account token sync over the hosts whose pool status is fresh; one runs at a time.
    fn sync_accounts(&mut self, manual: bool) {
        if self.account_sync.as_ref().is_some_and(|t| !t.is_finished()) {
            if manual {
                (self.notify)(Note::Synced("Account sync is already running.".to_owned()));
            }
            return;
        }
        let members: Vec<_> = {
            let pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
            self.hosts
                .iter()
                .filter_map(|(name, r)| {
                    let pool = pools
                        .get(name)
                        .filter(|p| p.at.elapsed() < Duration::from_secs(20))?;
                    Some((name.clone(), r.clone(), pool.group.clone()?))
                })
                .collect()
        };
        self.account_sync = Some(tokio::spawn(sync_accounts(
            members,
            self.notify.clone(),
            manual,
        )));
    }
}

/// Sends every host of a group the tokens of the group's other hosts; each host keeps the better token per
/// id, so hosts converge whichever side a token was added on. The client only relays: tokens stay in memory.
async fn sync_accounts(members: Vec<(String, Resilient, String)>, notify: Notify, manual: bool) {
    let report = |message: String| {
        if manual {
            notify(Note::Failed(message));
        } else {
            tracing::warn!("{message}");
        }
    };
    let mut groups: BTreeMap<String, Vec<(String, Resilient)>> = BTreeMap::new();
    for (name, r, group) in members {
        groups.entry(group).or_default().push((name, r));
    }
    let mut synced = 0;
    for (group, hosts) in groups.into_iter().filter(|(_, hosts)| hosts.len() > 1) {
        let mut exported = Vec::new();
        for (name, r) in &hosts {
            match r
                .call(Request::ExportAccounts {
                    group: group.clone(),
                })
                .await
            {
                Ok(Response::Accounts { accounts }) => exported.push((name.clone(), accounts)),
                Ok(_) => report(format!("{name}: unexpected reply to account sync")),
                Err(e) => report(format!("{name}: account sync: {e}")),
            }
        }
        for (name, r) in &hosts {
            let accounts: Vec<_> = exported
                .iter()
                .filter(|(from, _)| from != name)
                .flat_map(|(_, a)| a.iter().cloned())
                .collect();
            if accounts.is_empty() {
                continue;
            }
            match r
                .call(Request::ImportAccounts {
                    group: group.clone(),
                    accounts,
                })
                .await
            {
                Ok(_) => synced += 1,
                Err(e) => report(format!("{name}: account sync: {e}")),
            }
        }
    }
    if manual {
        notify(Note::Synced(if synced == 0 {
            "No other connected host shares this pool.".to_owned()
        } else {
            format!(
                "Account tokens synced to {synced} hosts. Seat status updates in a few seconds."
            )
        }));
    }
}

/// Lists a host's projects and each project's sessions.
async fn refresh(r: &Resilient, host: &str, notify: &Notify) {
    list_host(r, host, notify).await;
}

async fn share_pool(r: &Resilient, host: &str, notify: &Notify, pools: &Pools, production: bool) {
    let mut keys = Counts::new();
    let mut group = None;
    loop {
        // Only relay matching account IDs. Never relay a peer's contribution twice.
        let mut peers = Counts::new();
        let mut seats = std::collections::BTreeSet::new();
        for (name, pool) in pools.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if name != host
                && group.is_some()
                && pool.group == group
                && pool.at.elapsed() < Duration::from_secs(20)
            {
                seats.extend(pool.seats.iter().cloned());
                for (id, n) in &pool.counts {
                    if keys.contains_key(id) {
                        let total = peers.entry(id.clone()).or_default();
                        *total = total.saturating_add(*n);
                    }
                }
            }
        }
        let mut membership = seats.clone();
        let mut accounts = Vec::new();
        let mut platform = String::new();
        let req = Request::SyncPool {
            peers,
            group: group.clone(),
            seats: seats.into_iter().collect(),
        };
        let label = match r.call(req).await {
            Ok(Response::Pool {
                local,
                configured,
                pending,
                group: current,
                seats,
                platform: os,
                unavailable,
            }) => {
                platform = os;
                if group != current {
                    membership.clear();
                }
                group = current;
                membership.extend(seats.iter().cloned());
                accounts = crate::account_pool::describe(
                    host,
                    production,
                    group.as_deref(),
                    membership,
                    &local,
                    &unavailable,
                );
                keys = local.clone();
                let snapshot = PoolSnapshot {
                    at: std::time::Instant::now(),
                    counts: local,
                    group: group.clone(),
                    seats,
                };
                pools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(host.to_owned(), snapshot);
                let shared = group.is_some();
                let kind = if shared {
                    "Shared pool"
                } else {
                    "Account pool"
                };
                if configured + pending == 0 && !shared {
                    String::new()
                } else {
                    format!("{kind} · {configured} configured · {pending} need setup")
                }
            }
            _ => "Account pool unavailable".to_owned(),
        };
        notify(Note::Pool {
            host: host.to_owned(),
            label,
            platform,
            accounts,
        });
        tokio::time::sleep(Duration::from_secs(8)).await;
    }
}

async fn list_host(r: &Resilient, host: &str, notify: &Notify) -> bool {
    match r.call(Request::ListProjects).await {
        Ok(Response::Projects {
            projects,
            pool_sync,
        }) => {
            let ids: Vec<ProjectId> = projects.iter().map(|p| p.id.clone()).collect();
            notify(Note::Projects {
                host: host.to_owned(),
                projects,
            });
            for id in ids {
                list_sessions(r, host, id, notify).await;
            }
            notify(Note::Listed {
                host: host.to_owned(),
            });
            return pool_sync;
        }
        Ok(other) => notify(Note::Failed(format!("{host}: unexpected reply {other:?}"))),
        Err(e) => notify(Note::Failed(format!("{host}: projects: {e}"))),
    }
    false
}

async fn list_sessions(r: &Resilient, host: &str, project: ProjectId, notify: &Notify) {
    match r
        .call(Request::ListSessions {
            project: project.clone(),
            include_archived: false,
        })
        .await
    {
        Ok(Response::Sessions { sessions }) => notify(Note::Sessions {
            host: host.to_owned(),
            project,
            sessions,
        }),
        Ok(other) => notify(Note::Failed(format!("{host}: unexpected reply {other:?}"))),
        Err(e) => notify(Note::Failed(format!("{host}: sessions: {e}"))),
    }
}
