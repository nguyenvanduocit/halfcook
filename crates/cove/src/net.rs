//! Background networking: the client's Tailscale node, the direct routes added with a connect link, and one
//! reconnecting connection per host, on a tokio runtime in its own thread. The UI sends [`Cmd`]s and hears
//! [`Note`]s.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cove_net::{AuthState, Control, Dialer, DirectRoute, Link, NetError, Node, Resilient};

use crate::file_view::Read;
use crate::hosts::Channel;
use cove_proto::{
    AttachFrom, ContextDetail, ControlPush, Effort, ErrorCode, HostInfo, HostModels, ImageId,
    ImageInput, PermissionMode, Project, ProjectId, Request, Response, SessionEvent, SessionId,
    SessionInfo, SessionLive, SessionProcesses, TerminalId, TerminalInfo,
};
use cove_term::Frame;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

/// Turns of history fetched on open and per "load earlier".
const TURNS: u32 = 20;

/// Every cove host's tailnet node name starts with this.
const HOST_PREFIX: &str = "cove-host-";
/// How often the tailnet's peers are listed and the routes not reached yet are tried again.
const DISCOVER_EVERY: Duration = Duration::from_secs(10);
/// How long reaching a route may take before it counts as not reached.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// What the host on this Mac is called.
pub const THIS_MAC: &str = "This Mac";

/// What the UI asks of the network.
#[derive(Debug)]
pub enum Cmd {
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
        model: Option<String>,
        effort: Option<Effort>,
        /// Makes a fork or side chat of this session instead; `project` is the parent's.
        parent: Option<cove_proto::NewChild>,
    },
    /// Stream this session's events (the last turns first), alongside the other open sessions' streams.
    Open { host: String, session: SessionId },
    /// Stop streaming this session's events: no pane shows it any more.
    Close { host: String, session: SessionId },
    LoadBefore {
        host: String,
        session: SessionId,
        before_seq: u64,
    },
    /// Sub-folders of `path` on the host (its home and the recent folders when `None`), for the project picker.
    ListFolders { host: String, path: Option<String> },
    /// Replaces a host's settings; answered with `Note::HostSettings`.
    SetHostSettings {
        host: String,
        settings: cove_proto::HostSettings,
    },
    /// The Claude Code conversations on the host; answered with `Note::ClaudeCodeSessions`.
    ListClaudeCode { host: String },
    /// Opens a Claude Code conversation as a cove session; answered with `Note::ClaudeCodeOpened`, then
    /// `Note::SessionCreated`.
    OpenClaudeCode {
        host: String,
        claude_session: String,
        how: cove_proto::OpenHow,
    },
    /// What fills a session's context window; answered with `Note::ContextDetail`.
    GetContextDetail { host: String, session: SessionId },
    /// A session's CLI process tree; answered with `Note::Processes`.
    GetProcesses { host: String, session: SessionId },
    /// The bytes of an image a user message carries.
    GetImage {
        host: String,
        session: SessionId,
        image: ImageId,
    },
    /// An image file on the host that a reply shows; answered with `Note::Image` under `key`.
    ReadImage {
        host: String,
        session: SessionId,
        path: String,
        key: String,
    },
    /// A text file on the host that a reply cites; answered with `Note::Text` under `key`.
    ReadFile {
        host: String,
        session: SessionId,
        path: String,
        key: String,
    },
    /// An http(s) image a reply shows, downloaded by this app; answered with `Note::Image` under `key`.
    FetchImage { url: String, key: String },
    /// An image a tool result carries (base64), decoded off the UI thread; answered with `Note::Image` under `key`.
    DecodeImage { data_base64: String, key: String },
    /// A prompt, named `id`: the UI hears `Note::Delivered` once the host has it, or `Note::Undelivered` with all
    /// of it, to offer a retry.
    Prompt {
        id: u64,
        host: String,
        session: SessionId,
        text: String,
        images: Vec<ImageInput>,
        files: Vec<cove_proto::FileInput>,
    },
    /// Saves a file a sent prompt carried to `to` on this Mac; failures show as a toast.
    SaveFile {
        host: String,
        session: SessionId,
        file: cove_proto::FileId,
        to: std::path::PathBuf,
    },
    /// List the host's projects and their sessions again (a project the UI does not know appeared).
    Refresh { host: String },
    /// Delete a project with its sessions; the host refuses while a turn runs in it.
    DeleteProject { host: String, project: ProjectId },
    /// Archive a session: the host stops its Claude Code first, then answers.
    ArchiveSession { host: String, session: SessionId },
    /// A request answered by `Ok` or an error (interrupt, answers, mode), named `id`: the UI hears
    /// `Note::Answered` either way.
    Send { id: u64, host: String, req: Request },
    /// Replace the model ids saved on a host that lists models.
    SaveModels { host: String, ids: Vec<String> },
    /// Ask Claude Code on a host for its models again.
    ScanModels { host: String },
    /// Ask a session for a recap because the owner pressed for one, and tell when it is ready.
    Recap { host: String, session: SessionId },
    /// Copy account tokens between the connected hosts of each pool group now, and tell the outcome.
    SyncAccounts,
    /// Keep `route` (from a connect link) and reach the host on it, now and after every launch.
    AddDirect { route: DirectRoute },
    /// Starts a terminal in `project` at `cols` × `rows`; answered with `Note::TerminalOpened`.
    OpenTerminal {
        host: String,
        project: ProjectId,
        cols: u16,
        rows: u16,
    },
    /// Streams the terminal's frames as `Note::TermFrame`s, a snapshot first, until `DetachTerminal` or its shell
    /// exits; a link that drops before then is opened again, with a fresh snapshot.
    AttachTerminal {
        host: String,
        terminal: TerminalId,
        cols: u16,
        rows: u16,
    },
    DetachTerminal { host: String, terminal: TerminalId },
    /// Bytes for the attached terminal's program, sent as `Input` frames of at most `cove_term::MAX_CHUNK`.
    TermInput {
        host: String,
        terminal: TerminalId,
        bytes: Vec<u8>,
    },
    /// The page's grid fits `cols` × `rows` now: the terminal's link tells the host (a `Resize` frame), and a reattach
    /// asks for this size.
    TermSize {
        host: String,
        terminal: TerminalId,
        cols: u16,
        rows: u16,
    },
    /// The terminal's process tree; answered with `Note::TermProcesses`.
    TerminalProcesses { host: String, terminal: TerminalId },
    /// The ports the terminal's processes listen on; answered with `Note::TermPorts`.
    TerminalPorts { host: String, terminal: TerminalId },
    /// Stores files in the terminal's uploads folder on the host, which types their paths; failures show as a toast.
    Upload {
        host: String,
        terminal: TerminalId,
        files: Vec<cove_proto::FileInput>,
    },
    /// Streams the file at `path` on the terminal's host to `to` on this machine, or to `to` numbered (`name (2).ext`)
    /// when that name is taken; answered with `Note::Saved` and the path it took.
    Download {
        host: String,
        terminal: TerminalId,
        path: String,
        to: PathBuf,
    },
    /// Listens on this machine for `port` of the terminal's host; answered with `Note::Forwarding`.
    Forward {
        host: String,
        terminal: TerminalId,
        port: u16,
    },
    /// Stops forwarding `port` of the terminal's host.
    StopForward {
        host: String,
        terminal: TerminalId,
        port: u16,
    },
    /// Stops forwarding every port of the terminal, a forward still being set up too: the terminal is gone.
    StopForwards { host: String, terminal: TerminalId },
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
        /// `None` from a host older than model lists.
        models: Option<HostModels>,
        /// `None` from a host older than host settings.
        settings: Option<cove_proto::HostSettings>,
    },
    /// A host's settings now, after the user changed them.
    HostSettings {
        host: String,
        settings: cove_proto::HostSettings,
    },
    /// The models a host offers now.
    Models {
        host: String,
        models: HostModels,
    },
    /// A scan the user asked for ended.
    Scanned {
        host: String,
        result: Result<HostModels, String>,
    },
    /// A recap the owner asked for is logged, or could not be made.
    Recapped {
        host: String,
        session: SessionId,
        result: Result<(), String>,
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
    /// A session's model changed on its host.
    Model {
        host: String,
        session: SessionId,
        model: Option<String>,
    },
    /// A session's effort changed on its host.
    Effort {
        host: String,
        session: SessionId,
        effort: Option<Effort>,
    },
    /// The number of a session's running background shells changed on its host.
    Shells {
        host: String,
        session: SessionId,
        shells: u32,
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
    /// The answer to `ListClaudeCode`: the conversations, newest first, and how many the host has.
    ClaudeCodeSessions {
        host: String,
        listing: Result<(Vec<cove_proto::ClaudeCodeSession>, u32), String>,
    },
    /// The answer to `OpenClaudeCode`: the host's error text, or none when the session was made.
    ClaudeCodeOpened {
        host: String,
        error: Option<String>,
    },
    /// The answer to `ListFolders` for `asked` (`None`: the home folder).
    Folders {
        host: String,
        asked: Option<String>,
        listing: Result<Folders, String>,
    },
    Live {
        host: String,
        session: SessionId,
        live: SessionLive,
    },
    /// The answer to `GetContextDetail`, or why there is none, in words for the panel.
    ContextDetail {
        host: String,
        session: SessionId,
        detail: Result<ContextDetail, String>,
    },
    /// The answer to `GetProcesses`, or why there is none, in words for the panel.
    Processes {
        host: String,
        session: SessionId,
        processes: Result<SessionProcesses, String>,
    },
    /// The answer to `GetImage`, `ReadImage`, `FetchImage` or `DecodeImage`, decoded for display.
    Image {
        image: ImageId,
        shown: Result<gui::ImageSource, String>,
    },
    /// The answer to `ReadFile`, or to a `ReadImage` that named several files.
    Text {
        key: String,
        read: crate::file_view::Read,
    },
    /// A sent file was saved to `to`, or why not.
    Saved {
        to: std::path::PathBuf,
        result: Result<(), String>,
    },
    /// The host has prompt `id` (`Cmd::Prompt`): it shows next in its transcript or its queue.
    Delivered { id: u64 },
    /// The host answered request `id` (`Cmd::Send`); `error` says why it refused or was not reached, in words.
    Answered { id: u64, error: Option<String> },
    /// Prompt `id` did not reach the host, and why.
    Undelivered {
        id: u64,
        host: String,
        session: SessionId,
        text: String,
        images: Vec<ImageInput>,
        files: Vec<cove_proto::FileInput>,
        error: String,
    },
    /// The host archived the session, or says why it did not.
    SessionArchived {
        host: String,
        session: SessionId,
        error: Option<String>,
    },
    /// The host deleted the project.
    ProjectDeleted {
        host: String,
        project: ProjectId,
    },
    /// A host reached for the first time, keyed by its ID (a host older than host IDs: by its route).
    /// `local`: reached on this Mac's socket.
    Host {
        host: String,
        label: String,
        local: bool,
    },
    /// The routes found but not reached yet, as (route, label).
    Unreached {
        routes: Vec<(String, String)>,
    },
    /// A project's terminals, as its host lists them.
    Terminals {
        host: String,
        project: ProjectId,
        terminals: Vec<TerminalInfo>,
    },
    /// The host is older than terminals: it refused `OpenTerminal` as unsupported.
    TerminalsUnsupported { host: String },
    /// The host started the terminal `OpenTerminal` asked for.
    TerminalOpened { host: String, terminal: TerminalInfo },
    /// A frame of an attached terminal.
    TermFrame {
        host: String,
        terminal: TerminalId,
        frame: Frame,
    },
    /// The terminal cannot be attached any more: the host no longer has it.
    TermGone { host: String, terminal: TerminalId },
    /// The answer to `TerminalProcesses`, or why there is none, in words.
    TermProcesses {
        host: String,
        terminal: TerminalId,
        processes: Result<SessionProcesses, String>,
    },
    /// The answer to `TerminalPorts`, or why there is none, in words.
    TermPorts {
        host: String,
        terminal: TerminalId,
        ports: Result<Vec<cove_proto::PortInfo>, String>,
    },
    /// The answer to `Forward`: the port on this machine that reaches `port` of the host, or why there is none.
    Forwarding {
        host: String,
        terminal: TerminalId,
        port: u16,
        local: Result<u16, String>,
    },
    /// A request failed; the text says which and why.
    Failed(String),
    /// The outcome of a manual account sync.
    Synced(String),
}

/// A folder on a host and what the picker shows of it: its sub-folders, and for the home folder the recent ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    pub path: String,
    pub folders: Vec<String>,
    pub recent: Vec<String>,
}

type Notify = Arc<dyn Fn(Note) + Send + Sync>;

/// Starts the network thread. Hosts are found on this Mac's socket, on the saved direct routes and among
/// the tailnet's peers named `cove-host-…`; routes that answer with the same host ID are one host. `local` replaces the
/// socket path and turns Tailscale off (development and tests). `channel` picks this app's own node.
pub fn start(
    local: Option<PathBuf>,
    channel: Channel,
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
                Ok(rt) => rt.block_on(run(local, channel, rx, n)),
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
    /// Each host's connection, by host key.
    hosts: HashMap<String, Resilient>,
    /// Whether each host is the one on this Mac; set again when its socket route joins later.
    on_this_mac: HashMap<String, Arc<AtomicBool>>,
    /// Every route held by a host, to that host's key.
    routes: HashMap<String, String>,
    /// Routes being reached for the first time.
    probing: HashSet<String>,
    /// Routes found but not reached, to their label.
    unreached: BTreeMap<String, String>,
    /// The tailnet names hosts reported, added as routes once this Mac's node is signed in.
    later: Vec<(String, String)>,
    /// Routes a host dropped because another host answered on them.
    detached: mpsc::UnboundedSender<Dialer>,
    /// The event stream of each open session, by (host, session id).
    attached: HashMap<(String, String), JoinHandle<()>>,
    /// The account token sync in progress, if any.
    account_sync: Option<JoinHandle<()>>,
    /// Each attached terminal's link, by (host, terminal id).
    terminals: HashMap<(String, String), TermLink>,
    /// Each forwarded port's listener, by (host, terminal id, port on the host).
    forwards: HashMap<(String, String, u16), JoinHandle<()>>,
}

/// An attached terminal: the task that keeps its link, where typed bytes go, and the size a reattach asks for.
struct TermLink {
    task: JoinHandle<()>,
    input: mpsc::UnboundedSender<Vec<u8>>,
    size: watch::Sender<(u16, u16)>,
}

async fn run(
    local: Option<PathBuf>,
    channel: Channel,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    notify: Notify,
) {
    let production = local.is_none();
    let (detached_tx, mut detached_rx) = mpsc::unbounded_channel::<Dialer>();
    let (probed_tx, mut probed_rx) = mpsc::unbounded_channel::<(Dialer, Probed)>();
    let mut net = Net {
        production,
        pools: Pools::default(),
        listeners: HashMap::new(),
        notify: notify.clone(),
        hosts: HashMap::new(),
        on_this_mac: HashMap::new(),
        routes: HashMap::new(),
        probing: HashSet::new(),
        unreached: BTreeMap::new(),
        later: Vec::new(),
        detached: detached_tx,
        attached: HashMap::new(),
        account_sync: None,
        terminals: HashMap::new(),
        forwards: HashMap::new(),
    };
    let (node_tx, mut node_rx) = mpsc::unbounded_channel::<Arc<Node>>();
    let socket = match local {
        Some(socket) => {
            notify(Note::SignIn(SignIn::Local));
            socket
        }
        None => {
            let n = notify.clone();
            tokio::spawn(async move {
                if let Some(node) = sign_in(&n, channel).await {
                    let _ = node_tx.send(node);
                }
            });
            cove_net::host_socket(&cove_net::default_host_dir())
        }
    };
    let this_mac = Dialer::local(socket);
    let direct_path = crate::hosts::direct_file();
    let mut direct: Vec<Arc<DirectRoute>> = crate::hosts::load_direct(&direct_path)
        .into_iter()
        .map(Arc::new)
        .collect();
    let mut node: Option<Arc<Node>> = None;
    let mut account_tick = tokio::time::interval(ACCOUNT_SYNC_EVERY);
    let mut discover_tick = tokio::time::interval(DISCOVER_EVERY);
    loop {
        tokio::select! {
            _ = account_tick.tick() => net.sync_accounts(false),
            _ = discover_tick.tick() => {
                net.probe(this_mac.clone(), &probed_tx);
                for route in &direct {
                    net.probe(Dialer::Direct(route.clone()), &probed_tx);
                }
                if let Some(n) = &node {
                    for name in tailnet_hosts(n).await {
                        net.probe(Dialer::Tailnet(n.clone(), name), &probed_tx);
                    }
                }
            }
            cmd = rx.recv() => match cmd {
                None => return,
                Some(Cmd::AddDirect { route }) => {
                    let mut saved: Vec<DirectRoute> = direct
                        .iter()
                        .filter(|r| r.address() != route.address())
                        .map(|r| (**r).clone())
                        .collect();
                    saved.push(route);
                    if let Err(e) = crate::hosts::save_direct(&direct_path, &saved) {
                        notify(Note::Failed(format!("Saving the connection: {e}")));
                    }
                    // A new token for an address already held replaces the old route.
                    net.forget(&saved.last().map(DirectRoute::address).unwrap_or_default().to_owned());
                    direct = saved.into_iter().map(Arc::new).collect();
                    discover_tick.reset_immediately();
                }
                Some(cmd) => net.handle(cmd),
            },
            Some((dialer, probed)) = probed_rx.recv() => net.probed(dialer, probed, node.as_ref()),
            Some(dialer) = detached_rx.recv() => {
                net.routes.remove(&dialer.route());
                net.probe(dialer, &probed_tx);
            }
            Some(n) = node_rx.recv() => {
                for (host, name) in net.later.drain(..) {
                    if let Some(r) = net.hosts.get(&host) {
                        r.add_route(Dialer::Tailnet(n.clone(), name));
                    }
                }
                node = Some(n);
                discover_tick.reset_immediately();
            }
        }
    }
}

/// What a route answered when first reached: the host's identity, `None` from an older host.
type Probed = Result<Option<HostInfo>, String>;

/// The tailnet peers named `cove-host-…`; none while the node has no peer list yet.
async fn tailnet_hosts(node: &Node) -> Vec<String> {
    match tokio::time::timeout(PROBE_TIMEOUT, node.peers()).await {
        Ok(Ok(peers)) => peers
            .into_iter()
            .map(|p| p.hostname)
            .filter(|n| n.starts_with(HOST_PREFIX) && n.len() > HOST_PREFIX.len())
            .collect(),
        Ok(Err(e)) => {
            tracing::debug!(error = %e, "cannot list tailnet peers");
            vec![]
        }
        Err(_) => vec![],
    }
}

/// How a route is shown before its host answers.
fn route_label(dialer: &Dialer) -> String {
    match dialer {
        Dialer::Tailnet(_, name) => name.strip_prefix(HOST_PREFIX).unwrap_or(name).to_owned(),
        Dialer::Direct(r) => r.address().to_owned(),
        _ => THIS_MAC.to_owned(),
    }
}

impl Net {
    /// Reaches `dialer` once to learn which host it leads to, unless a host holds it already.
    fn probe(&mut self, dialer: Dialer, probed: &mpsc::UnboundedSender<(Dialer, Probed)>) {
        let route = dialer.route();
        if self.routes.contains_key(&route) || !self.probing.insert(route) {
            return;
        }
        let tx = probed.clone();
        tokio::spawn(async move {
            let answer = match tokio::time::timeout(PROBE_TIMEOUT, Control::connect(&dialer)).await
            {
                Ok(Ok(c)) => Ok(c.host().cloned()),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err("no answer".to_owned()),
            };
            let _ = tx.send((dialer, answer));
        });
    }

    /// A probe ended: the route joins the host it reaches, starts a new one, or waits for the next round.
    fn probed(&mut self, dialer: Dialer, probed: Probed, node: Option<&Arc<Node>>) {
        let route = dialer.route();
        self.probing.remove(&route);
        let info = match probed {
            Ok(info) => info,
            Err(e) => {
                tracing::debug!(%route, error = %e, "route not reached");
                self.set_unreached(&route, Some(route_label(&dialer)));
                return;
            }
        };
        self.set_unreached(&route, None);
        let key = info
            .as_ref()
            .map_or_else(|| route.clone(), |h| h.id.clone());
        let local = dialer.rank() == 0;
        let label = match &info {
            _ if local => THIS_MAC.to_owned(),
            Some(h) => h.name.clone(),
            None => route_label(&dialer),
        };
        match self.hosts.get(&key) {
            Some(r) => {
                r.add_route(dialer.clone());
                // The socket answered after the tailnet route: the host is this Mac's after all.
                if local {
                    if let Some(flag) = self.on_this_mac.get(&key) {
                        flag.store(true, Ordering::Relaxed);
                    }
                    (self.notify)(Note::Host {
                        host: key.clone(),
                        label,
                        local,
                    });
                }
            }
            None => {
                self.connect(&key, dialer.clone());
                (self.notify)(Note::Host {
                    host: key.clone(),
                    label,
                    local,
                });
            }
        }
        self.routes.insert(route, key.clone());
        // A host on this Mac also answers on its tailnet name: that route is the same host.
        if let Some(name) = info.and_then(|h| h.tailnet)
            && !self.routes.contains_key(&name)
        {
            self.set_unreached(&name, None);
            self.routes.insert(name.clone(), key.clone());
            match (node, self.hosts.get(&key)) {
                (Some(n), Some(r)) => r.add_route(Dialer::Tailnet(n.clone(), name)),
                _ => self.later.push((key, name)),
            }
        }
    }

    /// Lets go of `route` everywhere, so the next probe reaches it afresh (with a new token, say).
    fn forget(&mut self, route: &str) {
        if let Some(host) = self.routes.remove(route)
            && let Some(r) = self.hosts.get(&host)
        {
            r.remove_route(route);
        }
        self.set_unreached(route, None);
    }

    /// Shows `route` as found but not reached (`Some(label)`), or stops showing it (`None`).
    fn set_unreached(&mut self, route: &str, label: Option<String>) {
        let changed = match label {
            Some(l) => self.unreached.insert(route.to_owned(), l.clone()) != Some(l),
            None => self.unreached.remove(route).is_some(),
        };
        if changed {
            (self.notify)(Note::Unreached {
                routes: self
                    .unreached
                    .iter()
                    .map(|(r, l)| (r.clone(), l.clone()))
                    .collect(),
            });
        }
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

/// An iPhone or iPad: the app may not start processes, and the device name needs an entitlement.
#[cfg(target_os = "ios")]
fn machine_name() -> String {
    "iphone".to_owned()
}

/// This Mac's local host name (`scutil --get LocalHostName`), else `hostname -s`.
#[cfg(not(target_os = "ios"))]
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
        let local = Arc::new(AtomicBool::new(dialer.rank() == 0));
        self.on_this_mac.insert(host.to_owned(), local.clone());
        let r = Resilient::start(dialer);
        self.hosts.insert(host.to_owned(), r.clone());
        if let Some(mut dropped) = r.detached() {
            let to = self.detached.clone();
            tokio::spawn(async move {
                while let Some(d) = dropped.recv().await {
                    if to.send(d).is_err() {
                        return;
                    }
                }
            });
        }
        let (h, notify) = (host.to_owned(), self.notify.clone());
        let mut link = r.link();
        tokio::spawn(async move {
            loop {
                let up = *link.borrow_and_update() != Link::Down;
                notify(Note::Connected {
                    host: h.clone(),
                    up,
                });
                if link.changed().await.is_err() {
                    return;
                }
            }
        });
        let (h, notify) = (host.to_owned(), self.notify.clone());
        let mut connected = r.connected();
        let lister = r.clone();
        let pools = self.pools.clone();
        let production = self.production;
        let listener = tokio::spawn(async move {
            loop {
                let up = connected.borrow_and_update().is_some();
                let supported = up && list_host(&lister, &h, &notify).await;
                if supported {
                    tokio::select! {
                        _ = share_pool(&lister, &h, &local, &notify, &pools, production) => return,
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
                    Ok(ControlPush::ModelChanged { session, model, .. }) => notify(Note::Model {
                        host: h.clone(),
                        session,
                        model,
                    }),
                    Ok(ControlPush::EffortChanged {
                        session, effort, ..
                    }) => notify(Note::Effort {
                        host: h.clone(),
                        session,
                        effort,
                    }),
                    Ok(ControlPush::ShellsChanged {
                        session, shells, ..
                    }) => notify(Note::Shells {
                        host: h.clone(),
                        session,
                        shells,
                    }),
                    Ok(ControlPush::ModelsChanged { models }) => notify(Note::Models {
                        host: h.clone(),
                        models,
                    }),
                    Ok(ControlPush::Live { session, live, .. }) => notify(Note::Live {
                        host: h.clone(),
                        session,
                        live,
                    }),
                    Ok(ControlPush::TerminalsChanged { project }) => {
                        list_terminals(&r, &h, project, &notify).await
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => refresh(&r, &h, &notify).await,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
    }

    fn handle(&mut self, cmd: Cmd) {
        if let Cmd::FetchImage { url, key } = cmd {
            let notify = self.notify.clone();
            tokio::task::spawn_blocking(move || {
                let shown = download(&url).and_then(|bytes| {
                    crate::attach_images::decode(&bytes, crate::attach_images::REPLY)
                });
                notify(Note::Image {
                    image: ImageId(key),
                    shown,
                });
            });
            return;
        }
        if let Cmd::DecodeImage { data_base64, key } = cmd {
            let notify = self.notify.clone();
            tokio::task::spawn_blocking(move || {
                let shown = crate::attach_images::shown(&data_base64, crate::attach_images::REPLY);
                notify(Note::Image {
                    image: ImageId(key),
                    shown,
                });
            });
            return;
        }
        if let Cmd::Close { host, session } = &cmd {
            if let Some(stream) = self.attached.remove(&(host.clone(), session.0.clone())) {
                stream.abort();
            }
            return;
        }
        if let Cmd::DetachTerminal { host, terminal } = &cmd {
            if let Some(link) = self.terminals.remove(&(host.clone(), terminal.0.clone())) {
                link.task.abort();
            }
            return;
        }
        if let Cmd::TermInput {
            host,
            terminal,
            bytes,
        } = cmd
        {
            // Not attached (yet): what was typed has no terminal to go to.
            if let Some(link) = self.terminals.get(&(host, terminal.0)) {
                let _ = link.input.send(bytes);
            }
            return;
        }
        if let Cmd::StopForward {
            host,
            terminal,
            port,
        } = &cmd
        {
            if let Some(listener) = self.forwards.remove(&(host.clone(), terminal.0.clone(), *port)) {
                listener.abort();
            }
            return;
        }
        if let Cmd::StopForwards { host, terminal } = &cmd {
            self.forwards.retain(|(h, t, _), listener| {
                let ours = h == host && *t == terminal.0;
                if ours {
                    listener.abort();
                }
                !ours
            });
            return;
        }
        let host = match &cmd {
            Cmd::CreateProject { host, .. }
            | Cmd::CreateSession { host, .. }
            | Cmd::Open { host, .. }
            | Cmd::Close { host, .. }
            | Cmd::LoadBefore { host, .. }
            | Cmd::ListFolders { host, .. }
            | Cmd::ListClaudeCode { host }
            | Cmd::SetHostSettings { host, .. }
            | Cmd::OpenClaudeCode { host, .. }
            | Cmd::GetContextDetail { host, .. }
            | Cmd::GetProcesses { host, .. }
            | Cmd::GetImage { host, .. }
            | Cmd::ReadImage { host, .. }
            | Cmd::ReadFile { host, .. }
            | Cmd::Prompt { host, .. }
            | Cmd::SaveFile { host, .. }
            | Cmd::DeleteProject { host, .. }
            | Cmd::ArchiveSession { host, .. }
            | Cmd::Refresh { host }
            | Cmd::Send { host, .. }
            | Cmd::SaveModels { host, .. }
            | Cmd::ScanModels { host }
            | Cmd::Recap { host, .. }
            | Cmd::OpenTerminal { host, .. }
            | Cmd::AttachTerminal { host, .. }
            | Cmd::TermSize { host, .. }
            | Cmd::TerminalProcesses { host, .. }
            | Cmd::TerminalPorts { host, .. }
            | Cmd::Upload { host, .. }
            | Cmd::Download { host, .. }
            | Cmd::Forward { host, .. } => host,
            // The run loop takes `AddDirect`: it owns the saved routes.
            Cmd::SyncAccounts
            | Cmd::FetchImage { .. }
            | Cmd::DecodeImage { .. }
            | Cmd::AddDirect { .. }
            | Cmd::DetachTerminal { .. }
            | Cmd::TermInput { .. }
            | Cmd::StopForward { .. }
            | Cmd::StopForwards { .. } => return,
        }
        .clone();
        let Some(r) = self.hosts.get(&host).cloned() else {
            let error = format!("{host}: not a known host");
            (self.notify)(match cmd {
                Cmd::Send { id, .. } => Note::Answered {
                    id,
                    error: Some(error),
                },
                Cmd::Prompt {
                    id,
                    host,
                    session,
                    text,
                    images,
                    files,
                } => Note::Undelivered {
                    id,
                    host,
                    session,
                    text,
                    images,
                    files,
                    error,
                },
                _ => Note::Failed(error),
            });
            return;
        };
        let notify = self.notify.clone();
        match cmd {
            Cmd::Close { .. }
            | Cmd::SyncAccounts
            | Cmd::FetchImage { .. }
            | Cmd::DecodeImage { .. }
            | Cmd::AddDirect { .. }
            | Cmd::DetachTerminal { .. }
            | Cmd::TermInput { .. }
            | Cmd::StopForward { .. }
            | Cmd::StopForwards { .. } => {}
            Cmd::OpenTerminal {
                project,
                cols,
                rows,
                ..
            } => {
                tokio::spawn(async move {
                    let req = Request::OpenTerminal {
                        project: project.clone(),
                        cols,
                        rows,
                        folder: None,
                    };
                    match r.call(req).await {
                        Ok(Response::Terminal { terminal }) => {
                            notify(Note::TerminalOpened {
                                host: host.clone(),
                                terminal,
                            });
                            list_terminals(&r, &host, project, &notify).await;
                        }
                        Ok(other) => {
                            notify(Note::Failed(format!("{host}: unexpected reply {other:?}")))
                        }
                        Err(NetError::Refused {
                            code: ErrorCode::Unsupported,
                            ..
                        }) => notify(Note::TerminalsUnsupported { host }),
                        Err(e) => notify(Note::Failed(format!("{host}: new terminal: {e}"))),
                    }
                });
            }
            Cmd::AttachTerminal {
                terminal,
                cols,
                rows,
                ..
            } => {
                let key = (host.clone(), terminal.0.clone());
                if let Some(old) = self.terminals.remove(&key) {
                    old.task.abort();
                }
                let (size, sized) = watch::channel((cols, rows));
                let (input, typed) = mpsc::unbounded_channel();
                let task = tokio::spawn(terminal_link(r, host, terminal, sized, typed, notify));
                self.terminals.insert(key, TermLink { task, input, size });
            }
            Cmd::TermSize {
                terminal,
                cols,
                rows,
                ..
            } => {
                // The link tells the host (a `Resize` frame), so the host knows which of this Mac's apps asked.
                if let Some(link) = self.terminals.get(&(host.clone(), terminal.0.clone())) {
                    link.size.send_replace((cols, rows));
                }
            }
            Cmd::TerminalProcesses { terminal, .. } => {
                tokio::spawn(async move {
                    let req = Request::TerminalProcesses {
                        terminal: terminal.clone(),
                    };
                    let processes = match r.call(req).await {
                        Ok(Response::Processes { processes }) => Ok(processes),
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(e) => Err(refusal(&e)),
                    };
                    notify(Note::TermProcesses {
                        host,
                        terminal,
                        processes,
                    });
                });
            }
            Cmd::TerminalPorts { terminal, .. } => {
                tokio::spawn(async move {
                    let req = Request::TerminalPorts {
                        terminal: terminal.clone(),
                    };
                    let ports = match r.call(req).await {
                        Ok(Response::Ports { ports }) => Ok(ports),
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(e) => Err(refusal(&e)),
                    };
                    notify(Note::TermPorts {
                        host,
                        terminal,
                        ports,
                    });
                });
            }
            Cmd::Upload {
                terminal, files, ..
            } => {
                tokio::spawn(async move {
                    if let Err(e) = r.call(Request::UploadToTerminal { terminal, files }).await {
                        notify(Note::Failed(format!("{host}: upload: {}", refusal(&e))));
                    }
                });
            }
            Cmd::Download {
                terminal, path, to, ..
            } => {
                tokio::spawn(async move {
                    let (to, result) = match download_to(&r, &terminal, &path, &to).await {
                        Ok(saved) => (saved, Ok(())),
                        Err(e) => (to, Err(e)),
                    };
                    notify(Note::Saved { to, result });
                });
            }
            Cmd::Forward { terminal, port, .. } => {
                let key = (host.clone(), terminal.0.clone(), port);
                if let Some(old) = self.forwards.remove(&key) {
                    old.abort();
                }
                let listener = tokio::spawn(async move {
                    let listener = match crate::forward::listen(port).await {
                        Ok(l) => l,
                        Err(e) => {
                            notify(Note::Forwarding {
                                host,
                                terminal,
                                port,
                                local: Err(e.to_string()),
                            });
                            return;
                        }
                    };
                    let local = listener.local_addr().map(|a| a.port()).map_err(|e| e.to_string());
                    let ok = local.is_ok();
                    notify(Note::Forwarding {
                        host,
                        terminal: terminal.clone(),
                        port,
                        local,
                    });
                    if ok {
                        crate::forward::serve(listener, r, terminal, port).await;
                    }
                });
                self.forwards.insert(key, listener);
            }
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
            Cmd::CreateSession {
                project,
                mode,
                model,
                effort,
                parent,
                ..
            } => {
                tokio::spawn(async move {
                    match r
                        .call(Request::CreateSession {
                            project: project.clone(),
                            title: None,
                            mode,
                            model,
                            effort,
                            parent,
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
                    // A connection that drops first sends it again on the next one, so the window never keeps the
                    // transcript it last saw.
                    let req = Request::LoadBefore {
                        session: session.clone(),
                        before_seq: u64::MAX,
                        turns: TURNS,
                    };
                    let from = match r.call_until_answered(req).await {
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
            Cmd::SetHostSettings { settings, .. } => {
                tokio::spawn(async move {
                    match r.call(Request::SetHostSettings { settings }).await {
                        Ok(Response::HostSettings { settings }) => {
                            notify(Note::HostSettings { host, settings });
                        }
                        Ok(other) => {
                            notify(Note::Failed(format!("{host}: unexpected reply {other:?}")));
                        }
                        Err(e) => notify(Note::Failed(format!("{host}: saving settings: {e}"))),
                    }
                });
            }
            Cmd::ListClaudeCode { .. } => {
                tokio::spawn(async move {
                    let listing = match r.call(Request::ListClaudeCodeSessions).await {
                        Ok(Response::ClaudeCodeSessions { sessions, total }) => Ok((sessions, total)),
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(e) => Err(e.to_string()),
                    };
                    notify(Note::ClaudeCodeSessions { host, listing });
                });
            }
            Cmd::OpenClaudeCode {
                claude_session,
                how,
                ..
            } => {
                tokio::spawn(async move {
                    let req = Request::OpenClaudeCodeSession {
                        claude_session,
                        how,
                    };
                    let (session, error) = match r.call(req).await {
                        Ok(Response::Session { session }) => (Some(session), None),
                        Ok(other) => (None, Some(format!("unexpected reply {other:?}"))),
                        Err(e) => (None, Some(e.to_string())),
                    };
                    notify(Note::ClaudeCodeOpened {
                        host: host.clone(),
                        error,
                    });
                    if let Some(session) = session {
                        // The project can be new: list the host again before the session opens in it.
                        refresh(&r, &host, &notify).await;
                        notify(Note::SessionCreated { host, session });
                    }
                });
            }
            Cmd::ListFolders { path, .. } => {
                tokio::spawn(async move {
                    let listing = match r.call(Request::ListFolders { path: path.clone() }).await {
                        Ok(Response::Folders {
                            path,
                            folders,
                            recent,
                            ..
                        }) => Ok(Folders {
                            path,
                            folders,
                            recent,
                        }),
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(e) => Err(e.to_string()),
                    };
                    notify(Note::Folders {
                        host,
                        asked: path,
                        listing,
                    });
                });
            }
            Cmd::GetContextDetail { session, .. } => {
                tokio::spawn(async move {
                    let req = Request::GetContextDetail {
                        session: session.clone(),
                    };
                    let detail = match r.call(req).await {
                        Ok(Response::ContextDetail { detail }) => Ok(detail),
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(NetError::Refused {
                            code: ErrorCode::NotFound,
                            ..
                        }) => Err(NOT_RUNNING.to_owned()),
                        Err(e) => Err(refusal(&e)),
                    };
                    notify(Note::ContextDetail {
                        host,
                        session,
                        detail,
                    });
                });
            }
            Cmd::GetProcesses { session, .. } => {
                tokio::spawn(async move {
                    let req = Request::GetProcesses {
                        session: session.clone(),
                    };
                    let processes = match r.call(req).await {
                        Ok(Response::Processes { processes }) => Ok(processes),
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(e) => Err(refusal(&e)),
                    };
                    notify(Note::Processes {
                        host,
                        session,
                        processes,
                    });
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
                            crate::attach_images::shown(&data_base64, crate::attach_images::SENT)
                        }
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(e) => Err(e.to_string()),
                    };
                    notify(Note::Image { image, shown });
                });
            }
            Cmd::ReadImage {
                session, path, key, ..
            } => {
                tokio::spawn(async move {
                    let shown = match r.call(Request::ReadImage { session, path }).await {
                        Ok(Response::Image { data_base64, .. }) => {
                            crate::attach_images::shown(&data_base64, crate::attach_images::REPLY)
                        }
                        Ok(Response::Named { paths }) => {
                            notify(Note::Text {
                                key: key.clone(),
                                read: Read::Choices(paths),
                            });
                            Err("several files have this name".to_owned())
                        }
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(e) => Err(e.to_string()),
                    };
                    notify(Note::Image {
                        image: ImageId(key),
                        shown,
                    });
                });
            }
            Cmd::ReadFile {
                session, path, key, ..
            } => {
                tokio::spawn(async move {
                    let read = match r.call(Request::ReadFile { session, path }).await {
                        Ok(Response::Text { text, truncated }) => Read::Ready { text, truncated },
                        Ok(Response::Named { paths }) => Read::Choices(paths),
                        Ok(other) => Read::Failed(format!("unexpected reply {other:?}")),
                        Err(e) => Read::Failed(e.to_string()),
                    };
                    notify(Note::Text { key, read });
                });
            }
            Cmd::Prompt {
                id,
                session,
                text,
                images,
                files,
                ..
            } => {
                tokio::spawn(async move {
                    let req = Request::Prompt {
                        session: session.clone(),
                        text: text.clone(),
                        images: images.clone(),
                        files: files.clone(),
                    };
                    match r.call(req).await {
                        Ok(_) => notify(Note::Delivered { id }),
                        Err(e) => notify(Note::Undelivered {
                            id,
                            host,
                            session,
                            text,
                            images,
                            files,
                            error: e.to_string(),
                        }),
                    }
                });
            }
            Cmd::SaveFile {
                session, file, to, ..
            } => {
                tokio::spawn(async move {
                    let saved = match r.call(Request::GetFile { session, file }).await {
                        Ok(Response::File { data_base64, .. }) => base64::Engine::decode(
                            &base64::engine::general_purpose::STANDARD,
                            data_base64,
                        )
                        .map_err(|e| e.to_string())
                        .and_then(|bytes| std::fs::write(&to, bytes).map_err(|e| e.to_string())),
                        Ok(other) => Err(format!("unexpected answer: {other:?}")),
                        Err(e) => Err(e.to_string()),
                    };
                    notify(Note::Saved { to, result: saved });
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
            Cmd::ArchiveSession { session, .. } => {
                tokio::spawn(async move {
                    let error = r
                        .call(Request::ArchiveSession {
                            session: session.clone(),
                            archived: true,
                        })
                        .await
                        .err()
                        .map(|e| refusal(&e));
                    notify(Note::SessionArchived {
                        host,
                        session,
                        error,
                    });
                });
            }
            Cmd::SaveModels { ids, .. } => {
                tokio::spawn(async move {
                    match r.call(Request::SetSavedModels { ids }).await {
                        Ok(Response::Models { models }) => notify(Note::Models { host, models }),
                        Ok(other) => {
                            notify(Note::Failed(format!("{host}: unexpected reply {other:?}")))
                        }
                        Err(e) => notify(Note::Failed(format!("{host}: saving models: {e}"))),
                    }
                });
            }
            Cmd::ScanModels { .. } => {
                tokio::spawn(async move {
                    let result = match r.call(Request::ScanModels).await {
                        Ok(Response::Models { models }) => Ok(models),
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(e) => Err(e.to_string()),
                    };
                    notify(Note::Scanned { host, result });
                });
            }
            Cmd::Recap { session, .. } => {
                tokio::spawn(async move {
                    let req = Request::Recap {
                        session: session.clone(),
                        owner: true,
                    };
                    let result = match r.call(req).await {
                        Ok(Response::Ok) => Ok(()),
                        Ok(other) => Err(format!("unexpected reply {other:?}")),
                        Err(e) => Err(refusal(&e)),
                    };
                    notify(Note::Recapped {
                        host,
                        session,
                        result,
                    });
                });
            }
            Cmd::Send { id, req, .. } => {
                // The app asks for a recap on its own, not the owner: its failure is not theirs to read.
                let quiet = matches!(req, Request::Recap { .. });
                tokio::spawn(async move {
                    let error = match r.call(req).await {
                        Err(e) if quiet => {
                            tracing::info!(%host, error = %e, "no recap");
                            None
                        }
                        Err(e) => Some(format!("{host}: {}", refusal(&e))),
                        Ok(_) => None,
                    };
                    notify(Note::Answered { id, error });
                });
            }
        }
    }
}

/// Keeps `terminal`'s link open and hands its frames to the UI, opening it again with backoff when it drops before
/// the shell exits. Ends at `Exit`, when the host no longer has the terminal, or when `typed` closes (detached).
async fn terminal_link(
    r: Resilient,
    host: String,
    terminal: TerminalId,
    mut size: watch::Receiver<(u16, u16)>,
    mut typed: mpsc::UnboundedReceiver<Vec<u8>>,
    notify: Notify,
) {
    let mut attempt: u32 = 0;
    loop {
        let (cols, rows) = *size.borrow_and_update();
        let opened = match r.control().await {
            Ok(control) => {
                cove_net::TerminalLink::open(&control, control.dialer(), &terminal, cols, rows).await
            }
            Err(e) => Err(e),
        };
        match opened {
            Ok(mut link) => loop {
                tokio::select! {
                    frame = link.frames.recv() => {
                        let Some(frame) = frame else { break };
                        attempt = 0;
                        let exit = matches!(frame, Frame::Exit { .. });
                        notify(Note::TermFrame { host: host.clone(), terminal: terminal.clone(), frame });
                        if exit {
                            return;
                        }
                    }
                    changed = size.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let (cols, rows) = *size.borrow_and_update();
                        if link.input.send(Frame::Resize { cols, rows }).await.is_err() {
                            break;
                        }
                    }
                    bytes = typed.recv() => {
                        let Some(bytes) = bytes else { return };
                        for chunk in bytes.chunks(cove_term::MAX_CHUNK) {
                            if link.input.send(Frame::Input(chunk.to_vec())).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            },
            Err(NetError::Refused {
                code: ErrorCode::NotFound | ErrorCode::Unsupported,
                ..
            }) => {
                notify(Note::TermGone { host, terminal });
                return;
            }
            Err(e) => tracing::info!(%host, %terminal, error = %e, "terminal link"),
        }
        tokio::time::sleep(cove_net::backoff(attempt)).await;
        attempt = attempt.saturating_add(1);
    }
}

/// Streams `path` of `terminal`'s host into a file it creates at `wanted`, or at the first free numbered name
/// ([`numbered`]); answers the path it took. The file is created new, so a name that appears meanwhile or a symlink
/// at it is skipped, never written through; a stream that ends short or runs long removes only the file it created.
async fn download_to(
    r: &Resilient,
    terminal: &TerminalId,
    path: &str,
    wanted: &std::path::Path,
) -> Result<PathBuf, String> {
    use tokio::io::AsyncWriteExt as _;
    let control = r.control().await.map_err(|e| e.to_string())?;
    let mut d = cove_net::download(&control, control.dialer(), terminal, path)
        .await
        .map_err(|e| refusal(&e))?;
    let (mut file, to) = create_free(wanted).await?;
    let written = async {
        while let Some(chunk) = d.chunks.recv().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        }
        file.flush().await.map_err(|e| e.to_string())
    }
    .await;
    match written {
        Ok(()) => Ok(to),
        Err(e) => {
            drop(file);
            let _ = tokio::fs::remove_file(&to).await;
            Err(e)
        }
    }
}

/// A new file at `wanted`, or at `wanted` numbered 2, 3… when a name is taken.
async fn create_free(wanted: &std::path::Path) -> Result<(tokio::fs::File, PathBuf), String> {
    for n in 1..=999 {
        let to = numbered(wanted, n);
        match tokio::fs::OpenOptions::new().write(true).create_new(true).open(&to).await {
            Ok(file) => return Ok((file, to)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("every numbered name is taken".to_owned())
}

/// `wanted` itself for `n` 1, else its name numbered before the extension as a browser numbers a download:
/// `name (n).ext`, `name (n)`.
fn numbered(wanted: &std::path::Path, n: u32) -> PathBuf {
    if n <= 1 {
        return wanted.to_path_buf();
    }
    let name = wanted.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let numbered = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
        _ => format!("{name} ({n})"),
    };
    wanted.with_file_name(numbered)
}

/// Why a session has no context or processes to show: no CLI runs for it.
pub(crate) const NOT_RUNNING: &str =
    "Claude is not running in this session; its next prompt starts it.";

/// Why a call failed, in words; a host older than the request says it does not do that yet.
fn refusal(e: &NetError) -> String {
    match e {
        NetError::Refused {
            code: ErrorCode::Unsupported,
            ..
        } => "This host does not do this yet; update cove on it.".to_owned(),
        other => other.to_string(),
    }
}

/// The image at the http(s) `url`, at most [`crate::attach_images::MAX_BYTES`]; blocks, so call it off the runtime.
fn download(url: &str) -> Result<Vec<u8>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into();
    let mut reply = agent.get(url).call().map_err(|e| e.to_string())?;
    reply
        .body_mut()
        .with_config()
        .limit(crate::attach_images::MAX_BYTES as u64)
        .read_to_vec()
        .map_err(|e| e.to_string())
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

async fn share_pool(
    r: &Resilient,
    host: &str,
    on_this_mac: &AtomicBool,
    notify: &Notify,
    pools: &Pools,
    production: bool,
) {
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
                    on_this_mac.load(Ordering::Relaxed),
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
            models,
            settings,
        }) => {
            let ids: Vec<ProjectId> = projects.iter().map(|p| p.id.clone()).collect();
            notify(Note::Projects {
                host: host.to_owned(),
                projects,
                models,
                settings,
            });
            for id in ids {
                list_sessions(r, host, id.clone(), notify).await;
                list_terminals(r, host, id, notify).await;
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

/// Lists `project`'s terminals; a host older than terminals has none, and says nothing.
async fn list_terminals(r: &Resilient, host: &str, project: ProjectId, notify: &Notify) {
    match r
        .call(Request::ListTerminals {
            project: project.clone(),
        })
        .await
    {
        Ok(Response::Terminals { terminals }) => notify(Note::Terminals {
            host: host.to_owned(),
            project,
            terminals,
        }),
        Ok(other) => notify(Note::Failed(format!("{host}: unexpected reply {other:?}"))),
        Err(NetError::Refused {
            code: ErrorCode::Unsupported,
            ..
        }) => {}
        Err(e) => notify(Note::Failed(format!("{host}: terminals: {e}"))),
    }
}
