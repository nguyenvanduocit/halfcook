//! The host daemon: answers cove requests over the unix socket and the tailnet.
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use cove_net::{AuthState, Caller, Endpoint, Handler, NetError, Node, ServerHandle, serve};
use cove_proto::{
    AttachFrom, ChildKind, ControlPush, ErrorCode, EventKind, HostInfo, NodeAuth, NodeState,
    Parent, PermissionMode, Request, Response, SessionEvent, SessionId, SessionProcesses,
    SessionStatus, TitleSource,
};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::eventlog::EventLog;
use crate::images::ImageStore;
use crate::launcher::Launcher;
use crate::peers::{Discovery, Peers};
use crate::procscan::ProcScan;
use crate::session::{HostCtx, SessionError, SessionHandle, Survivor};
use crate::store::{Store, StoreError};

pub struct DaemonConfig {
    pub state_dir: PathBuf,
    pub launcher: Arc<dyn Launcher>,
    pub procscan: Arc<dyn ProcScan>,
    pub env: Vec<(String, String)>,
    pub idle: Duration,
    /// This machine's name in messages to the owner.
    pub host_name: String,
    /// Tailscale node name (`cove-host-<machine>`); `None` serves no tailnet listener.
    pub node_name: Option<String>,
    /// Address of the direct listener (plain HTTP for a reverse proxy, callers with a token); `None` serves none.
    pub direct: Option<SocketAddr>,
    /// Where the other cove hosts come from.
    pub discovery: Discovery,
    /// How long another host may take to answer before it counts as unreachable.
    pub reach_timeout: Duration,
    /// Loopback address of the agents' MCP endpoint; `None` serves none and gives sessions no MCP server.
    pub mcp_addr: Option<SocketAddr>,
}

#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Net(#[from] NetError),
    #[error("agents' MCP endpoint: {0}")]
    Mcp(#[from] std::io::Error),
    #[error("host-id: {0}")]
    HostId(std::io::Error),
    #[error("terminals: {0}")]
    Terminals(std::io::Error),
}

/// Path of the local control socket under `state_dir`.
#[must_use]
pub fn socket_path(state_dir: &Path) -> PathBuf {
    cove_net::host_socket(state_dir)
}

/// The line `cove-host status` and the README show about Tailscale key expiry.
#[must_use]
pub fn key_expiry_hint(node_name: &str) -> String {
    format!(
        "Disable key expiry for {node_name} in the Tailscale admin console, or the host leaves the tailnet when its key expires"
    )
}

#[derive(Default)]
struct Tailnet {
    node: Option<Arc<Node>>,
    server: Option<ServerHandle>,
    bring_up: Option<JoinHandle<()>>,
}

pub struct Daemon {
    me: Weak<Daemon>,
    ctx: Arc<HostCtx>,
    state_dir: PathBuf,
    node_name: Option<String>,
    host_name: String,
    /// This host's ID (`host_id::load_or_create`).
    host_id: String,
    peers: Peers,
    /// The name control assigned to the node, once known; cleared when the node stops.
    assigned_name: Mutex<Option<String>>,
    sessions: Mutex<HashMap<SessionId, SessionHandle>>,
    tailnet: tokio::sync::Mutex<Tailnet>,
    /// The sessions agents of this host watch (`Agents::watch`).
    watches: crate::agents::Watches,
    /// Samples the process trees of the sessions' CLIs.
    processes: Arc<crate::procscan::ProcessSampler>,
    /// A restart accepted (`Request::RestartHost`); `run` stops and runs the program again.
    restart: watch::Sender<Option<crate::restart::Asked>>,
    /// The terminals of this host's projects.
    terminals: Arc<crate::terminal::Terminals>,
}

/// A running daemon; `stop` closes listeners, the tailnet node and every Claude process.
pub struct DaemonHandle {
    daemon: Arc<Daemon>,
    server: ServerHandle,
    mcp: Option<(SocketAddr, JoinHandle<()>)>,
}

impl DaemonHandle {
    /// The agent operations of this daemon (what its MCP tools run).
    #[must_use]
    pub fn agents(&self) -> crate::agents::Agents {
        crate::agents::Agents::new(Arc::downgrade(&self.daemon))
    }

    /// Where the agents' MCP endpoint listens, when it runs.
    #[must_use]
    pub fn mcp_addr(&self) -> Option<SocketAddr> {
        self.mcp.as_ref().map(|(a, _)| *a)
    }

    pub async fn stop(self) {
        if let Some((_, task)) = &self.mcp {
            task.abort();
        }
        self.server.stop();
        self.daemon.stop_tailnet().await;
        let handles: Vec<SessionHandle> = self.daemon.sessions().drain().map(|(_, h)| h).collect();
        // Together: closing one CLI can take 15 s (stdin, then SIGTERM, then SIGKILL), and a supervisor that
        // stops the host kills it before a queue of them ends, leaving their CLIs running with no host.
        futures_util::future::join_all(handles.iter().map(SessionHandle::shutdown)).await;
    }
}

/// Opens the state, starts a task per session, serves the unix socket and, with a node name, brings
/// the tailnet node up (the tailnet listener starts once the node is signed in).
pub async fn start(cfg: DaemonConfig) -> Result<DaemonHandle, DaemonError> {
    let store = Store::open(&cfg.state_dir)?;
    let host_id = crate::host_id::load_or_create(&cfg.state_dir).map_err(DaemonError::HostId)?;
    // The agents' endpoint is optional: a taken port leaves the host running without it.
    let mcp_listener = match cfg.mcp_addr {
        Some(addr) => match crate::mcp::bind(addr).await {
            Ok(l) => Some(l),
            Err(e) => {
                tracing::error!(%addr, error = %e, "agents' MCP endpoint not started");
                None
            }
        },
        None => None,
    };
    let mcp_base = match &mcp_listener {
        Some(l) => Some(format!("http://{}", l.local_addr()?)),
        None => None,
    };
    let (pushes, _) = broadcast::channel(256);
    let ctx = Arc::new(HostCtx {
        store: Arc::new(Mutex::new(store)),
        images: ImageStore::new(&cfg.state_dir),
        files: crate::files::FileStore::new(&cfg.state_dir),
        accounts: crate::accounts::AccountPool::new(&cfg.state_dir),
        launcher: cfg.launcher,
        procscan: cfg.procscan,
        env: cfg.env,
        idle: cfg.idle,
        host_name: cfg.host_name.clone(),
        pushes,
        mcp_base,
    });
    let terminals =
        crate::terminal::Terminals::load(&cfg.state_dir, ctx.env.clone(), ctx.pushes.clone())
            .map_err(DaemonError::Terminals)?;
    let daemon = Arc::new_cyclic(|me| Daemon {
        me: me.clone(),
        ctx,
        state_dir: cfg.state_dir.clone(),
        node_name: cfg.node_name,
        host_name: cfg.host_name,
        host_id,
        peers: Peers::new(cfg.discovery, cfg.reach_timeout),
        assigned_name: Mutex::new(None),
        sessions: Mutex::new(HashMap::new()),
        tailnet: tokio::sync::Mutex::new(Tailnet::default()),
        watches: crate::agents::Watches::default(),
        processes: Arc::default(),
        restart: watch::Sender::new(None),
        terminals,
    });
    // What the CLI offers is known before any session starts.
    let probe = daemon.ctx.clone();
    tokio::spawn(async move {
        if let Some(init) = probe.launcher.initialize().await {
            probe.keep_claude_models(&init);
        }
    });
    let kept = crate::restart::kept_terminals(&cfg.state_dir);
    let mut survivors = take_survivors(&cfg.state_dir, &daemon.terminals, kept);
    let records = daemon.ctx.store().all_sessions();
    for record in records {
        let id = record.info.id.clone();
        match EventLog::open(&cfg.state_dir, &id) {
            Ok(log) => {
                let survivor = survivors.remove(&id);
                daemon.sessions().insert(
                    id,
                    SessionHandle::spawn(daemon.ctx.clone(), record, log, survivor),
                );
            }
            Err(e) => tracing::error!(session = %id, error = %e, "cannot open the session log"),
        }
    }
    let mut endpoints = vec![Endpoint::Local(socket_path(&cfg.state_dir))];
    if let Some(addr) = cfg.direct {
        endpoints.push(Endpoint::Direct {
            addr,
            tokens: cove_net::tokens_file(&cfg.state_dir),
        });
    }
    let server = serve(daemon.clone(), endpoints).await?;
    if daemon.node_name.is_some() {
        daemon.start_tailnet(None).await?;
    }
    let mcp = match mcp_listener {
        Some(listener) => Some(crate::mcp::serve(
            listener,
            crate::agents::Agents::new(Arc::downgrade(&daemon)),
        )?),
        None => None,
    };
    if let Some(pending) = crate::restart::take(&cfg.state_dir) {
        crate::agents::Agents::new(Arc::downgrade(&daemon)).announce_restart(pending);
    }
    Ok(DaemonHandle {
        daemon,
        server,
        mcp,
    })
}

/// Runs until SIGINT or SIGTERM (Ctrl+C, Ctrl+Break or the console closing on Windows), or until a restart is
/// accepted: then it records what the restart owes in the state dir, for the next run to settle.
pub async fn run(cfg: DaemonConfig) -> Result<crate::restart::Exit, DaemonError> {
    let state_dir = cfg.state_dir.clone();
    let handle = start(cfg).await?;
    let mut asked = handle.daemon.restart.subscribe();
    let restart = tokio::select! {
        r = stop_signal() => { r?; None }
        a = asked.wait_for(Option::is_some) => a.ok().and_then(|a| a.clone()),
    };
    let Some(restart) = restart else {
        tracing::info!("stopping");
        handle.stop().await;
        return Ok(crate::restart::Exit::Stop);
    };
    tracing::info!(notify = ?restart.notify, fresh = restart.fresh, "restarting");
    let asked_ms = crate::restart::now_ms();
    tokio::time::sleep(crate::restart::REPLY_GRACE).await;
    // Before the busy sessions are counted: a CLI that keeps running cuts nobody off.
    let keep = handle.daemon.ctx.store().settings().keep_claude_on_restart;
    let survivors = if restart.fresh || !keep {
        vec![]
    } else {
        handle.daemon.detach_all().await
    };
    let mut cut_off = handle.daemon.busy_sessions().await;
    cut_off.retain(|id| !survivors.iter().any(|(s, _)| s == id));
    // The terminals' shells keep running when the host's setting says so and the restart is not fresh; otherwise
    // they are ended before the exec. The kept masters are handed over after the sessions' three pipes each.
    let keep_terminals = handle
        .daemon
        .ctx
        .store()
        .settings()
        .keep_terminals_on_restart;
    let terminals = {
        let keep = !restart.fresh && keep_terminals;
        let (all, first) = (handle.daemon.terminals.clone(), survivors.len() * 3);
        tokio::task::spawn_blocking(move || all.for_restart(first, keep))
            .await
            .unwrap_or_default()
    };
    let pending = crate::restart::Pending {
        notify: restart.notify,
        cut_off,
        old_pid: std::process::id(),
        asked_ms,
        terminals: terminals.kept.clone(),
    };
    if let Err(e) = crate::restart::save(&state_dir, &pending) {
        tracing::error!(error = %e, "cannot record the restart; nobody hears when the host is back");
    }
    handle.stop().await;
    if !survivors.is_empty() || !terminals.kept.is_empty() {
        let (kept, shells) = (survivors.len(), terminals.kept.len());
        match hand_over(&state_dir, survivors, terminals) {
            Ok(()) => tracing::info!(
                sessions = kept,
                terminals = shells,
                "claude and the shells keep running across the restart"
            ),
            // The fds close with this process: each CLI sees its stdin end, and the new host marks the turn cut;
            // each shell is hung up, and the new host shows its terminal ended.
            Err(e) => {
                tracing::error!(error = %e, "cannot hand the running claude processes and shells over")
            }
        }
    }
    Ok(crate::restart::Exit::Restart)
}

/// Where a restart that keeps `claude` running writes each session's state, in the order its fds are handed over.
fn survivors_path(state_dir: &Path) -> PathBuf {
    state_dir.join("survivors.json")
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedSession {
    id: SessionId,
    saved: crate::session::Saved,
}

/// Writes the survivors' state, then queues their fds, and after them the terminals' masters, for the program the
/// restart `exec`s. The file appears only once the fds are queued: the started host reads fd 0 only when it finds
/// the file.
#[cfg(unix)]
fn hand_over(
    state_dir: &Path,
    survivors: Vec<(SessionId, Survivor)>,
    terminals: crate::terminal::Handover,
) -> std::io::Result<()> {
    use std::os::fd::AsFd as _;
    let mut saved = Vec::with_capacity(survivors.len());
    let mut fds = Vec::with_capacity(survivors.len());
    for (id, survivor) in survivors {
        saved.push(SavedSession {
            id,
            saved: survivor.saved,
        });
        fds.push(survivor.fds);
    }
    let path = survivors_path(state_dir);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        serde_json::to_vec(&saved).map_err(std::io::Error::other)?,
    )?;
    let borrowed: Vec<_> = fds
        .iter()
        .flat_map(|f| f.iter().map(|fd| fd.as_fd()))
        .chain(terminals.masters.iter().map(|m| m.as_fd()))
        .collect();
    if let Err(e) = crate::handover::give(&borrowed) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, &path)
}

#[cfg(not(unix))]
fn hand_over(
    _: &Path,
    _: Vec<(SessionId, Survivor)>,
    _: crate::terminal::Handover,
) -> std::io::Result<()> {
    Ok(())
}

/// The sessions whose `claude` the host before this `exec` handed over. Read once: the file is removed, so a later
/// start (a crash, a reboot) does not look for fds that are gone. The terminals' masters, which follow the sessions'
/// fds, go to `terminals` for the `kept` ones; without the file they stay ended.
#[cfg(unix)]
fn take_survivors(
    state_dir: &Path,
    terminals: &crate::terminal::Terminals,
    kept: Vec<crate::terminal::Kept>,
) -> HashMap<SessionId, Survivor> {
    let path = survivors_path(state_dir);
    let Ok(text) = std::fs::read(&path) else {
        return HashMap::new();
    };
    let _ = std::fs::remove_file(&path);
    let saved: Vec<SavedSession> = match serde_json::from_slice(&text) {
        Ok(saved) => saved,
        Err(e) => {
            tracing::error!(error = %e, "cannot read the sessions the restart kept running");
            return HashMap::new();
        }
    };
    let mut fds = match crate::handover::take() {
        Ok(fds) => fds,
        Err(e) => {
            tracing::error!(error = %e, "cannot take over the claude processes the restart kept running");
            return HashMap::new();
        }
    };
    let Some(first_master) = fds.len().checked_sub(kept.len()) else {
        tracing::error!(
            fds = fds.len(),
            terminals = kept.len(),
            "the handed-over files do not match the terminals"
        );
        return HashMap::new();
    };
    let masters = fds.split_off(first_master);
    terminals.adopt(kept, (first_master..).zip(masters).collect());
    if fds.len() != saved.len() * 3 {
        tracing::error!(
            fds = fds.len(),
            sessions = saved.len(),
            "the handed-over files do not match the sessions"
        );
        return HashMap::new();
    }
    let mut fds = fds.into_iter();
    let mut out = HashMap::new();
    for s in saved {
        if let (Some(stdin), Some(stdout), Some(stderr)) = (fds.next(), fds.next(), fds.next()) {
            out.insert(
                s.id,
                Survivor {
                    saved: s.saved,
                    fds: [stdin, stdout, stderr],
                },
            );
        }
    }
    out
}

#[cfg(not(unix))]
fn take_survivors(
    _: &Path,
    _: &crate::terminal::Terminals,
    _: Vec<crate::terminal::Kept>,
) -> HashMap<SessionId, Survivor> {
    HashMap::new()
}

#[cfg(not(windows))]
async fn stop_signal() -> Result<(), DaemonError> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(NetError::Io)?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    Ok(())
}

/// Windows has no SIGTERM. A console's Ctrl+Break and close events take the same shutdown path as
/// Ctrl+C; `schtasks /End` terminates the process outright, like SIGKILL.
#[cfg(windows)]
async fn stop_signal() -> Result<(), DaemonError> {
    let mut brk = tokio::signal::windows::ctrl_break().map_err(NetError::Io)?;
    let mut close = tokio::signal::windows::ctrl_close().map_err(NetError::Io)?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = brk.recv() => {}
        _ = close.recv() => {}
    }
    Ok(())
}

/// A refused request, answered as `Response::Error`. Kept apart from `Response` so an `Err` stays small.
#[derive(Debug)]
pub(crate) struct Refusal {
    code: ErrorCode,
    message: String,
}

impl From<Refusal> for Response {
    fn from(r: Refusal) -> Self {
        Response::Error {
            code: r.code,
            message: r.message,
        }
    }
}

fn error(code: ErrorCode, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
    }
}

fn store_error(e: &StoreError) -> Refusal {
    let code = match e {
        StoreError::InvalidPath { .. } => ErrorCode::InvalidPath,
        // Clients older than files know no code of their own for a bad attachment.
        StoreError::InvalidImage(_) | StoreError::InvalidFile(_) => ErrorCode::InvalidImage,
        StoreError::NotFound(_) => ErrorCode::NotFound,
        _ => ErrorCode::Internal,
    };
    error(code, e.to_string())
}

fn session_error(e: &SessionError) -> Refusal {
    match e {
        SessionError::NoSuchRequest(_)
        | SessionError::WrongKind(..)
        | SessionError::NoSuchQueued(_) => error(ErrorCode::NotFound, e.to_string()),
        SessionError::InvalidImage(_) | SessionError::InvalidFile(_) => {
            error(ErrorCode::InvalidImage, e.to_string())
        }
        SessionError::Store(s) => store_error(s),
        SessionError::Account(_) | SessionError::Busy => error(ErrorCode::Forbidden, e.to_string()),
        SessionError::Claude(_) | SessionError::Closed => error(ErrorCode::Internal, e.to_string()),
    }
}

fn done(r: Result<(), SessionError>) -> Response {
    r.map_or_else(|e| session_error(&e).into(), |()| Response::Ok)
}

impl Daemon {
    /// Detaches every session's running `claude`, together, for a restart that keeps them running.
    #[cfg(unix)]
    async fn detach_all(&self) -> Vec<(SessionId, Survivor)> {
        let handles: Vec<(SessionId, SessionHandle)> = self
            .sessions()
            .iter()
            .map(|(id, h)| (id.clone(), h.clone()))
            .collect();
        futures_util::future::join_all(
            handles
                .iter()
                .map(|(id, h)| async move { h.detach().await.map(|s| (id.clone(), s)) }),
        )
        .await
        .into_iter()
        .flatten()
        .collect()
    }

    #[cfg(not(unix))]
    async fn detach_all(&self) -> Vec<(SessionId, Survivor)> {
        vec![]
    }

    /// Sessions running a turn or waiting for an answer: a stop cuts them off.
    async fn busy_sessions(&self) -> Vec<SessionId> {
        let handles: Vec<(SessionId, SessionHandle)> = self
            .sessions()
            .iter()
            .map(|(id, h)| (id.clone(), h.clone()))
            .collect();
        let mut busy = Vec::new();
        for (id, h) in handles {
            if let Ok((SessionStatus::Running | SessionStatus::WaitingForUser, _)) =
                h.status().await
            {
                busy.push(id);
            }
        }
        busy
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, SessionHandle>> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn handle(&self, id: &SessionId) -> Result<SessionHandle, Refusal> {
        self.sessions()
            .get(id)
            .cloned()
            .ok_or_else(|| error(ErrorCode::NotFound, format!("session {id} not found")))
    }

    /// This host's name in agent addresses: the name control assigned to the node when it is up,
    /// else the requested node name, else the machine name.
    /// Where this daemon keeps its state and its log.
    pub(crate) fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// The environment `claude` runs with (the captured login shell's); empty = the daemon's own.
    pub(crate) fn claude_env(&self) -> &[(String, String)] {
        &self.ctx.env
    }

    /// This host's ID, the one a `cove://` session link names it by.
    pub(crate) fn host_id(&self) -> &str {
        &self.host_id
    }

    pub(crate) async fn self_name(&self) -> String {
        if let Some(name) = self.lock_name().clone() {
            return name;
        }
        if let Some(node) = self.node().await
            && let Ok(Ok(name)) =
                tokio::time::timeout(crate::peers::NODE_TIMEOUT, node.assigned_name()).await
        {
            *self.lock_name() = Some(name.clone());
            return name;
        }
        self.node_name
            .clone()
            .unwrap_or_else(|| self.host_name.clone())
    }

    fn lock_name(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.assigned_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) async fn node(&self) -> Option<Arc<Node>> {
        self.tailnet.lock().await.node.clone()
    }

    pub(crate) fn peers(&self) -> &Peers {
        &self.peers
    }

    pub(crate) fn watches(&self) -> &crate::agents::Watches {
        &self.watches
    }

    /// Takes a delivered prompt in as `priority` says. When the session was idle, answers once its
    /// status has moved (the turn started, or failed to), so a status read right after `send` never
    /// sees the idle state from before the message. A busy session answers at once.
    async fn deliver(
        &self,
        session: &SessionId,
        prompt: String,
        files: Vec<cove_proto::FileInput>,
        priority: cove_proto::Priority,
    ) -> Result<Response, Refusal> {
        let handle = self.handle(session)?;
        let mut pushes = self.ctx.pushes.subscribe();
        handle
            .send(prompt, vec![], files, priority)
            .await
            .map_err(|e| session_error(&e))?;
        let moved = async {
            loop {
                match pushes.recv().await {
                    Ok(ControlPush::StatusChanged { session: s, .. }) if s == *session => return,
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => return,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        };
        let idle = matches!(handle.status().await, Ok((SessionStatus::Idle, _)));
        if idle {
            let _ = tokio::time::timeout(crate::deliver::START_WAIT, moved).await;
        }
        Ok(Response::Ok)
    }

    fn push(&self, push: ControlPush) {
        let _ = self.ctx.pushes.send(push);
    }

    async fn start_tailnet(&self, auth_key: Option<String>) -> Result<(), NetError> {
        let Some(name) = &self.node_name else {
            return Ok(());
        };
        let node = Arc::new(Node::start(&self.state_dir, name, auth_key).await?);
        let me = self.me.clone();
        let waiting = node.clone();
        let bring_up = tokio::spawn(async move {
            if let Err(e) = waiting.wait_authorized(Duration::from_secs(2)).await {
                tracing::error!(error = %e, "tailnet sign-in failed");
                return;
            }
            let Some(daemon) = me.upgrade() else { return };
            match serve(daemon.clone(), vec![Endpoint::Tailnet(waiting)]).await {
                Ok(server) => daemon.tailnet.lock().await.server = Some(server),
                Err(e) => tracing::error!(error = %e, "tailnet listener failed"),
            }
        });
        let mut t = self.tailnet.lock().await;
        t.node = Some(node);
        t.bring_up = Some(bring_up);
        Ok(())
    }

    async fn stop_tailnet(&self) {
        let mut t = self.tailnet.lock().await;
        if let Some(task) = t.bring_up.take() {
            task.abort();
        }
        if let Some(server) = t.server.take() {
            server.stop();
        }
        // Peer connections dial through the node and end with their last handle.
        self.peers.clear();
        *self.lock_name() = None;
        if let Some(node) = t.node.take() {
            let deadline = tokio::time::Instant::now() + crate::peers::NODE_TIMEOUT;
            while Arc::strong_count(&node) > 1 && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            match Arc::try_unwrap(node) {
                Ok(node) => node.shutdown().await,
                Err(_) => tracing::warn!("the tailnet node is still in use; not shut down"),
            }
        }
    }

    async fn node_state(&self) -> NodeState {
        let hostname = self.node_name.clone().unwrap_or_default();
        let key_expiry_hint = key_expiry_hint(&hostname);
        let node = self.tailnet.lock().await.node.clone();
        let Some(node) = node else {
            return NodeState {
                state: NodeAuth::Off,
                hostname,
                tailnet: None,
                login_url: None,
                key_expiry_hint,
            };
        };
        match node.auth_state().await {
            Ok(AuthState::Authorized) => NodeState {
                state: NodeAuth::Authorized,
                hostname,
                tailnet: node.tailnet().await.ok().flatten(),
                login_url: None,
                key_expiry_hint,
            },
            Ok(AuthState::NeedsLogin(url)) => NodeState {
                state: NodeAuth::NeedsLogin,
                hostname,
                tailnet: None,
                login_url: Some(url.to_string()),
                key_expiry_hint,
            },
            Err(e) => {
                tracing::warn!(error = %e, "tailnet state unknown");
                NodeState {
                    state: NodeAuth::NeedsLogin,
                    hostname,
                    tailnet: None,
                    login_url: None,
                    key_expiry_hint,
                }
            }
        }
    }

    async fn node_login(&self, auth_key: Option<String>) -> Response {
        if self.node_name.is_none() {
            return error(
                ErrorCode::Forbidden,
                "the tailnet is off (cove-host run --no-tailnet)",
            )
            .into();
        }
        let state = self.node_state().await;
        if let (NodeAuth::NeedsLogin, Some(key)) = (state.state, auth_key) {
            self.stop_tailnet().await;
            if let Err(e) = self.start_tailnet(Some(key)).await {
                return error(ErrorCode::Internal, e.to_string()).into();
            }
            return Response::Node {
                node: self.node_state().await,
            };
        }
        Response::Node { node: state }
    }

    async fn node_logout(&self) -> Response {
        if self.node_name.is_none() {
            return error(
                ErrorCode::Forbidden,
                "the tailnet is off (cove-host run --no-tailnet)",
            )
            .into();
        }
        self.stop_tailnet().await;
        if let Err(e) = std::fs::remove_file(Node::key_file(&self.state_dir))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return error(ErrorCode::Internal, e.to_string()).into();
        }
        if let Err(e) = self.start_tailnet(None).await {
            return error(ErrorCode::Internal, e.to_string()).into();
        }
        Response::Node {
            node: self.node_state().await,
        }
    }

    /// Which cove session holds each Claude conversation, and which cove project each folder is.
    fn cove_owners(
        &self,
    ) -> (
        HashMap<String, SessionId>,
        HashMap<String, cove_proto::ProjectId>,
    ) {
        let store = self.ctx.store();
        let sessions = store
            .all_sessions()
            .into_iter()
            .filter_map(|r| Some((r.claude_session_id?, r.info.id)))
            .collect();
        let projects = store
            .projects()
            .into_iter()
            .map(|p| (p.path, p.id))
            .collect();
        (sessions, projects)
    }

    async fn list_claude_code(&self) -> Result<Response, Refusal> {
        let (in_cove, projects) = self.cove_owners();
        let sampler = Arc::clone(&self.processes);
        let (sessions, total) = tokio::task::spawn_blocking(move || {
            let dir = crate::claude_code::claude_dir(&crate::folders::home_dir());
            crate::claude_code::list(&dir, &in_cove, &projects, &sampler)
        })
        .await
        .map_err(|e| {
            error(
                ErrorCode::Internal,
                format!("cannot list Claude Code sessions: {e}"),
            )
        })?;
        Ok(Response::ClaudeCodeSessions { sessions, total })
    }

    /// Makes a cove session of a Claude Code conversation, in the project for its folder, with its transcript as
    /// the session's history.
    async fn open_claude_code(
        &self,
        claude_session: String,
        how: cove_proto::OpenHow,
    ) -> Result<Response, Refusal> {
        use cove_proto::OpenHow;
        let (in_cove, projects) = self.cove_owners();
        if how != OpenHow::Fork && in_cove.contains_key(&claude_session) {
            return Err(error(
                ErrorCode::Forbidden,
                "this conversation is already a session in cove",
            ));
        }
        let dir = crate::claude_code::claude_dir(&crate::folders::home_dir());
        let sampler = Arc::clone(&self.processes);
        let (id, at) = (claude_session.clone(), dir.clone());
        let (transcript, process) =
            tokio::task::spawn_blocking(move || crate::claude_code::locate(&at, &id, &sampler))
                .await
                .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
                .ok_or_else(|| {
                    error(
                        ErrorCode::NotFound,
                        format!("no Claude Code conversation {claude_session} on this host"),
                    )
                })?;
        if let Some(p) = &process {
            match how {
                OpenHow::Resume => {
                    return Err(error(
                        ErrorCode::Forbidden,
                        format!(
                            "Claude Code process {} has this conversation open; take it over or fork it",
                            p.pid
                        ),
                    ));
                }
                OpenHow::TakeOver => {
                    let (scan, pid) = (Arc::clone(&self.ctx.procscan), p.pid);
                    let gone = tokio::task::spawn_blocking(move || scan.end(pid))
                        .await
                        .unwrap_or(false);
                    if !gone {
                        return Err(error(
                            ErrorCode::Internal,
                            format!("Claude Code process {pid} did not end"),
                        ));
                    }
                }
                OpenHow::Fork => {}
            }
        }
        let cwd = process
            .as_ref()
            .map(|p| p.cwd.clone())
            .or_else(|| transcript.cwd.clone())
            .ok_or_else(|| {
                error(
                    ErrorCode::NotFound,
                    "the conversation names no folder to work in",
                )
            })?;
        let title = crate::claude_code::title(&transcript, process.as_ref());
        let history = {
            let (path, id, host) = (
                transcript.path.clone(),
                claude_session.clone(),
                self.ctx.host_name.clone(),
            );
            tokio::task::spawn_blocking(move || crate::claude_code::history(&path, &id, &host))
                .await
                .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
                .map_err(|e| {
                    error(
                        ErrorCode::Internal,
                        format!("cannot read the transcript: {e}"),
                    )
                })?
        };
        let record = {
            let mut store = self.ctx.store();
            let project = match projects.get(&cwd) {
                Some(p) => p.clone(),
                None => {
                    store
                        .create_project("", &cwd, false)
                        .map_err(|e| store_error(&e))?
                        .id
                }
            };
            let fork = (how == OpenHow::Fork).then(|| {
                (
                    crate::store::ForkStart {
                        claude_session: claude_session.clone(),
                        uuid: None,
                    },
                    None,
                )
            });
            let record = store
                .create_session(
                    &project,
                    Some(title),
                    PermissionMode::Default,
                    None,
                    None,
                    fork,
                )
                .map_err(|e| store_error(&e))?;
            if how == OpenHow::Fork {
                record
            } else {
                store
                    .update_session(&record.info.id, |r| {
                        r.claude_session_id = Some(claude_session.clone());
                    })
                    .map_err(|e| store_error(&e))?
            }
        };
        let mut log =
            EventLog::open(&self.state_dir, &record.info.id).map_err(|e| store_error(&e))?;
        for kind in history {
            log.append(kind).map_err(|e| store_error(&e))?;
        }
        let info = record.info.clone();
        self.sessions().insert(
            info.id.clone(),
            SessionHandle::spawn(self.ctx.clone(), record, log, None),
        );
        self.push(ControlPush::SessionsChanged {
            project: info.project_id.clone(),
        });
        Ok(Response::Session { session: info })
    }

    async fn delete_project(&self, project: &cove_proto::ProjectId, by: &str) -> Response {
        let records = self.ctx.store().sessions(project, true);
        if records.iter().any(|r| {
            matches!(
                r.info.status,
                SessionStatus::Running | SessionStatus::WaitingForUser
            )
        }) {
            return error(
                ErrorCode::Forbidden,
                "a turn is running in this project; stop it first",
            )
            .into();
        }
        for r in &records {
            let handle = self.sessions().remove(&r.info.id);
            if let Some(h) = handle {
                h.shutdown().await;
            }
        }
        // Hung up only once the project is gone, so a refused delete leaves its shells running. A terminal opened
        // meanwhile is closed by `OpenTerminal` itself.
        match self.ctx.store().delete_project(project) {
            Ok(()) => {
                self.terminals.close_project(project, by);
                Response::Ok
            }
            Err(e) => store_error(&e).into(),
        }
    }

    pub(crate) async fn dispatch(
        &self,
        caller: &Caller,
        req: Request,
    ) -> Result<Response, Refusal> {
        let by = caller.name();
        Ok(match req {
            Request::Hello { .. } => Response::Ok,
            Request::SyncPool {
                peers,
                group,
                seats,
            } => self
                .ctx
                .accounts
                .sync(peers, group, seats)
                .map_err(|e| error(ErrorCode::Internal, e))?,
            Request::ExportAccounts { group } => self
                .ctx
                .accounts
                .export(&group)
                .map_err(|e| error(ErrorCode::Forbidden, e))?,
            Request::ImportAccounts { group, accounts } => self
                .ctx
                .accounts
                .import(&group, &accounts)
                .map_err(|e| error(ErrorCode::Forbidden, e))?,
            Request::ListProjects => {
                // One statement each: the store's lock is not reentrant, and `models` takes it too.
                let projects = self.ctx.store().projects();
                Response::Projects {
                    pool_sync: true,
                    projects,
                    models: Some(self.ctx.models()),
                    settings: Some(self.ctx.store().settings()),
                }
            }
            Request::SetHostSettings { settings } => {
                self.ctx
                    .store()
                    .set_settings(settings)
                    .map_err(|e| store_error(&e))?;
                Response::HostSettings { settings }
            }
            Request::ScanModels => {
                let answered = match self.ctx.launcher.initialize().await {
                    Some(init) => self.ctx.keep_claude_models(&init),
                    None => false,
                };
                if !answered {
                    return Err(error(
                        ErrorCode::Internal,
                        "Claude Code did not list its models".to_owned(),
                    ));
                }
                Response::Models {
                    models: self.ctx.models(),
                }
            }
            Request::SetSavedModels { ids } => {
                self.ctx
                    .store()
                    .set_saved_models(crate::models::clean_ids(ids))
                    .map_err(|e| error(ErrorCode::Internal, e.to_string()))?;
                self.ctx.models_changed();
                Response::Models {
                    models: self.ctx.models(),
                }
            }
            Request::CreateProject {
                name,
                path,
                create_dir,
            } => {
                let project = self
                    .ctx
                    .store()
                    .create_project(&name, &path, create_dir)
                    .map_err(|e| store_error(&e))?;
                Response::Project { project }
            }
            Request::DeleteProject { project } => self.delete_project(&project, &by).await,
            Request::ListSessions {
                project,
                include_archived,
            } => {
                let store = self.ctx.store();
                if store.project(&project).is_none() {
                    return Err(error(
                        ErrorCode::NotFound,
                        format!("project {project} not found"),
                    ));
                }
                Response::Sessions {
                    sessions: store
                        .sessions(&project, include_archived)
                        .into_iter()
                        .map(|r| r.info)
                        .collect(),
                }
            }
            Request::CreateSession {
                project,
                title,
                mode,
                model,
                effort,
                parent: None,
            } => {
                let record = self
                    .ctx
                    .store()
                    .create_session(&project, title, mode, model, effort, None)
                    .map_err(|e| store_error(&e))?;
                let log = EventLog::open(&self.state_dir, &record.info.id)
                    .map_err(|e| store_error(&e))?;
                let info = record.info.clone();
                self.sessions().insert(
                    info.id.clone(),
                    SessionHandle::spawn(self.ctx.clone(), record, log, None),
                );
                self.push(ControlPush::SessionsChanged { project });
                Response::Session { session: info }
            }
            Request::CreateSession {
                title,
                mode,
                model,
                effort,
                parent: Some(child),
                ..
            } => {
                let parent = self.ctx.store().session(&child.session).ok_or_else(|| {
                    error(
                        ErrorCode::NotFound,
                        format!("session {} not found", child.session),
                    )
                })?;
                let Some(claude_session) = parent.claude_session_id.clone() else {
                    return Err(error(
                        ErrorCode::Forbidden,
                        "this session has no conversation to fork yet",
                    ));
                };
                let point = crate::children::fork_point(
                    &self.state_dir,
                    &child.session,
                    child.at,
                    &claude_session,
                )
                .map_err(|e| store_error(&e))?;
                let project = parent.info.project_id.clone();
                // A side chat stays its parent's; a fork is a session of its own.
                let link = (child.kind == ChildKind::SideChat).then(|| Parent {
                    session: child.session.clone(),
                    at: point.at,
                    kind: cove_proto::SideChatKind,
                });
                // A fork or side chat left on the default mode runs in its parent's.
                let mode = if mode == PermissionMode::Default {
                    parent.info.mode
                } else {
                    mode
                };
                let record = self
                    .ctx
                    .store()
                    .create_session(
                        &project,
                        // A fork is listed beside its parent, so it is named after it.
                        title.or_else(|| {
                            (child.kind == ChildKind::Fork)
                                .then(|| format!("Fork: {}", parent.info.title))
                        }),
                        mode,
                        model.or(parent.info.model),
                        effort.or(parent.info.effort),
                        Some((point.start, link)),
                    )
                    .map_err(|e| store_error(&e))?;
                if child.kind == ChildKind::Fork {
                    crate::children::copy_history(
                        &self.state_dir,
                        &child.session,
                        point.at,
                        &record.info.id,
                    )
                    .map_err(|e| store_error(&e))?;
                }
                let mut log = EventLog::open(&self.state_dir, &record.info.id)
                    .map_err(|e| store_error(&e))?;
                // A fork made mid-turn copies the parent's turn as far as the fork point, where the fork's own
                // conversation ends: close it there, so the fork does not take it for a turn its host cut off.
                for request_id in log.open_requests() {
                    log.append(EventKind::RequestResolved {
                        request_id,
                        by: "forked".to_owned(),
                    })
                    .map_err(|e| store_error(&e))?;
                }
                if log.turn_open() {
                    log.append(EventKind::Done { cost_usd: None })
                        .map_err(|e| store_error(&e))?;
                }
                log.append(EventKind::ForkedFrom {
                    session: child.session,
                    at: point.at,
                    kind: child.kind,
                })
                .map_err(|e| store_error(&e))?;
                let info = record.info.clone();
                let handle = SessionHandle::spawn(self.ctx.clone(), record, log, None);
                if child.kind == ChildKind::SideChat {
                    // Queued before the side chat is announced, so the person's first prompt waits for it.
                    let brief = crate::children::side_chat_brief(
                        &parent.info.title,
                        &format!("{}/{}", self.self_name().await, parent.info.id.0),
                    );
                    if let Err(e) = handle.brief(brief).await {
                        tracing::warn!(session = %info.id.0, error = %e, "could not brief the side chat");
                    }
                }
                self.sessions().insert(info.id.clone(), handle);
                self.push(ControlPush::SessionsChanged { project });
                Response::Session { session: info }
            }
            Request::RenameSession { session, title } => {
                let record = self
                    .ctx
                    .store()
                    .update_session(&session, |r| {
                        r.info.title = title.trim().to_owned();
                        r.info.title_source = TitleSource::User;
                    })
                    .map_err(|e| store_error(&e))?;
                self.push(ControlPush::SessionsChanged {
                    project: record.info.project_id.clone(),
                });
                Response::Session {
                    session: record.info,
                }
            }
            Request::ArchiveSession { session, archived } => {
                self.handle(&session)?;
                // A session's side chats are archived and restored with it.
                let family = self.ctx.store().family(&session);
                let mut result = Ok(());
                for id in family {
                    if let Ok(handle) = self.handle(&id) {
                        result = result.and(handle.archive(archived).await);
                    }
                }
                done(result)
            }
            Request::DeleteSession { session } => {
                self.handle(&session)?;
                let project = self
                    .ctx
                    .store()
                    .session(&session)
                    .map(|r| r.info.project_id);
                // Side chats go first, then the session: none is left pointing at a parent that is gone.
                let family = self.ctx.store().family(&session);
                for id in family {
                    let handle = self.sessions().remove(&id);
                    if let Some(handle) = handle {
                        handle.shutdown().await;
                    }
                    self.ctx
                        .store()
                        .delete_session(&id)
                        .map_err(|e| store_error(&e))?;
                }
                if let Some(project) = project {
                    self.push(ControlPush::SessionsChanged { project });
                }
                Response::Ok
            }
            Request::Attach { session, .. } => done(self.handle(&session)?.announce_live().await),
            Request::LoadBefore {
                session,
                before_seq,
                turns,
            } => {
                let events = self
                    .handle(&session)?
                    .load_before(before_seq, turns)
                    .await
                    .map_err(|e| session_error(&e))?;
                Response::Events { events }
            }
            Request::GetImage { session, image } => {
                let (media_type, bytes) = self
                    .ctx
                    .images
                    .get(&session, &image)
                    .map_err(|e| store_error(&e))?;
                Response::Image {
                    media_type,
                    data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                }
            }
            Request::SelfImproveTarget => {
                let store = self.ctx.store();
                let project =
                    crate::improve::load(&self.state_dir, &store).map_err(|e| store_error(&e))?;
                Response::SelfImproveTarget { project }
            }
            Request::GetFile { session, file } => {
                let (name, bytes) = self
                    .ctx
                    .files
                    .get(&session.0, &file)
                    .map_err(|e| store_error(&e))?;
                Response::File {
                    name,
                    data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                }
            }
            Request::ReadImage { session, path } => {
                let project = {
                    let store = self.ctx.store();
                    store
                        .session(&session)
                        .and_then(|r| store.project(&r.info.project_id))
                        .ok_or_else(|| {
                            error(ErrorCode::NotFound, format!("session {session} not found"))
                        })?
                        .path
                };
                match crate::folders::locate(std::path::Path::new(&project), &path).await {
                    Err(paths) => Response::Named { paths },
                    Ok(path) => {
                        let (media_type, bytes) =
                            crate::images::read_file(std::path::Path::new(&project), &path)
                                .map_err(|e| store_error(&e))?;
                        Response::Image {
                            media_type,
                            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                        }
                    }
                }
            }
            Request::ReadFile { session, path } => {
                let project = {
                    let store = self.ctx.store();
                    store
                        .session(&session)
                        .and_then(|r| store.project(&r.info.project_id))
                        .ok_or_else(|| {
                            error(ErrorCode::NotFound, format!("session {session} not found"))
                        })?
                        .path
                };
                match crate::folders::locate(std::path::Path::new(&project), &path).await {
                    Err(paths) => Response::Named { paths },
                    Ok(path) => {
                        let (text, truncated) =
                            crate::text_file::read(std::path::Path::new(&project), &path)
                                .map_err(|e| store_error(&e))?;
                        Response::Text { text, truncated }
                    }
                }
            }
            Request::Prompt {
                session,
                text,
                images,
                files,
            } => done(self.handle(&session)?.prompt(text, images, files).await),
            Request::Interrupt { session } => done(self.handle(&session)?.interrupt().await),
            Request::Deliver {
                session,
                from,
                text,
                files,
                priority,
            } => {
                if !crate::deliver::allowed(caller, &from) {
                    return Err(error(
                        ErrorCode::Forbidden,
                        format!("{by} may not send as {from}"),
                    ));
                }
                let prompt = crate::deliver::prompt_text(&from, &text);
                self.deliver(&session, prompt, files, priority).await?
            }
            Request::StopTask { session, task_id } => {
                done(self.handle(&session)?.stop_task(task_id).await)
            }
            Request::AnswerPermission {
                session,
                request_id,
                decision,
            } => done(
                self.handle(&session)?
                    .answer_permission(request_id, decision, by)
                    .await,
            ),
            Request::AnswerQuestion {
                session,
                request_id,
                answers,
            } => done(
                self.handle(&session)?
                    .answer_question(request_id, answers, by)
                    .await,
            ),
            Request::AnswerPlan {
                session,
                request_id,
                approve,
                mode_after,
            } => done(
                self.handle(&session)?
                    .answer_plan(request_id, approve, mode_after, by)
                    .await,
            ),
            Request::AnswerElicitation {
                session,
                request_id,
                action,
            } => done(
                self.handle(&session)?
                    .answer_elicitation(request_id, action, by)
                    .await,
            ),
            Request::SetPermissionMode { session, mode } => {
                done(self.handle(&session)?.set_permission_mode(mode).await)
            }
            Request::SetModel { session, model } => {
                done(self.handle(&session)?.set_model(model).await)
            }
            Request::SetEffort { session, effort } => {
                done(self.handle(&session)?.set_effort(effort).await)
            }
            Request::SetAccount { session, seat } => {
                done(self.handle(&session)?.set_account(seat).await)
            }
            Request::EditQueued { session, id, text } => {
                done(self.handle(&session)?.edit_queued(id, text).await)
            }
            Request::RemoveQueued { session, id } => {
                done(self.handle(&session)?.remove_queued(id).await)
            }
            Request::SteerQueued { session, id } => {
                done(self.handle(&session)?.steer_queued(id).await)
            }
            Request::ReorderQueue { session, ids } => {
                done(self.handle(&session)?.reorder_queue(ids).await)
            }
            Request::GetContextDetail { session } => {
                let usage = self
                    .handle(&session)?
                    .context_detail()
                    .await
                    .map_err(|e| session_error(&e))?
                    .ok_or_else(|| {
                        error(
                            ErrorCode::NotFound,
                            format!("Claude Code is not running for session {session}"),
                        )
                    })?;
                let home = crate::folders::home_dir();
                let detail = crate::mapping::context_detail(&usage, &home.to_string_lossy())
                    .map_err(|e| {
                        error(
                            ErrorCode::Internal,
                            format!("cannot read Claude Code's context usage: {e}"),
                        )
                    })?;
                Response::ContextDetail { detail }
            }
            Request::GetProcesses { session } => {
                let cli = self
                    .handle(&session)?
                    .cli_process()
                    .await
                    .map_err(|e| session_error(&e))?;
                let processes = match cli {
                    Some(cli) => {
                        let processes = match cli.pid {
                            Some(pid) => {
                                let sampler = self.processes.clone();
                                tokio::task::spawn_blocking(move || sampler.tree(pid))
                                    .await
                                    .map_err(|e| {
                                        error(
                                            ErrorCode::Internal,
                                            format!("cannot read the process table: {e}"),
                                        )
                                    })?
                            }
                            None => Vec::new(),
                        };
                        SessionProcesses { processes }
                    }
                    None => SessionProcesses::default(),
                };
                Response::Processes { processes }
            }
            Request::ListTerminals { project } => {
                if self.ctx.store().project(&project).is_none() {
                    return Err(error(
                        ErrorCode::NotFound,
                        format!("project {project} not found"),
                    ));
                }
                Response::Terminals {
                    terminals: self.terminals.list(&project),
                }
            }
            Request::OpenTerminal {
                project,
                cols,
                rows,
                folder,
            } => {
                let found = self.ctx.store().project(&project);
                let Some(found) = found else {
                    return Err(error(
                        ErrorCode::NotFound,
                        format!("project {project} not found"),
                    ));
                };
                if found.missing {
                    return Err(error(
                        ErrorCode::InvalidPath,
                        format!("{} no longer exists on this host", found.path),
                    ));
                }
                let start = match folder {
                    Some(f) => Path::new(&found.path).join(f),
                    None => PathBuf::from(&found.path),
                };
                if !start.is_dir() {
                    return Err(error(
                        ErrorCode::InvalidPath,
                        format!("{} is not a folder on this host", start.display()),
                    ));
                }
                let terminals = self.terminals.clone();
                let opened = project.clone();
                let terminal = tokio::task::spawn_blocking(move || {
                    terminals.open(&opened, &start, cols, rows)
                })
                .await
                .map_err(|e| error(ErrorCode::Internal, format!("cannot start a terminal: {e}")))?
                .map_err(|e| error(ErrorCode::Internal, format!("cannot start a terminal: {e}")))?;
                // The project was deleted while the shell started: its terminals are already closed, so this one is.
                if self.ctx.store().project(&project).is_none() {
                    let _ = self.terminals.close(&terminal.id, &by, "its project was deleted while it opened");
                    return Err(error(
                        ErrorCode::NotFound,
                        format!("project {project} not found"),
                    ));
                }
                Response::Terminal { terminal }
            }
            Request::AttachTerminal { terminal, .. } => {
                if !self.terminals.exists(&terminal) {
                    return Err(error(
                        ErrorCode::NotFound,
                        format!("terminal {terminal} not found"),
                    ));
                }
                Response::Ok
            }
            Request::CloseTerminal { terminal } => {
                self.terminals
                    .close(&terminal, &by, "a close request")
                    .map_err(|code| error(code, format!("terminal {terminal} not found")))?;
                Response::Ok
            }
            Request::TerminalProcesses { terminal } => {
                let processes = self.terminal_processes(&terminal).await?;
                Response::Processes {
                    processes: SessionProcesses { processes },
                }
            }
            Request::TerminalPorts { terminal } => {
                let pids: Vec<u32> = self
                    .terminal_processes(&terminal)
                    .await?
                    .iter()
                    .map(|p| p.pid)
                    .collect();
                let failed =
                    |e: String| error(ErrorCode::Internal, format!("cannot list ports: {e}"));
                let ports =
                    tokio::task::spawn_blocking(move || crate::terminal::ports::listening(&pids))
                        .await
                        .map_err(|e| failed(e.to_string()))?
                        .map_err(|e| failed(e.to_string()))?;
                Response::Ports { ports }
            }
            Request::KillTerminalProcess { terminal, pid } => {
                let Some((shell, _)) = self.terminals.pids(&terminal) else {
                    return Err(error(
                        ErrorCode::NotFound,
                        format!("terminal {terminal} has no running shell"),
                    ));
                };
                if pid == shell {
                    return Err(error(
                        ErrorCode::Forbidden,
                        "this is the terminal's shell; close the terminal instead",
                    ));
                }
                let sampler = self.processes.clone();
                let scan = Arc::clone(&self.ctx.procscan);
                let gone = tokio::task::spawn_blocking(move || {
                    // Only a process under this terminal's shell, found as the Processes tab lists them.
                    if !sampler.tree(shell).iter().any(|p| p.pid == pid) {
                        return None;
                    }
                    Some(scan.end(pid))
                })
                .await
                .map_err(|e| error(ErrorCode::Internal, format!("cannot end the process: {e}")))?;
                match gone {
                    None => {
                        return Err(error(
                            ErrorCode::NotFound,
                            format!("process {pid} is not under this terminal's shell"),
                        ));
                    }
                    Some(false) => {
                        return Err(error(
                            ErrorCode::Internal,
                            format!("process {pid} did not end"),
                        ));
                    }
                    Some(true) => Response::Ok,
                }
            }
            Request::UploadToTerminal { terminal, files } => {
                let not_found = |code| error(code, format!("terminal {terminal} not found"));
                if files.len() > cove_proto::MAX_FILES {
                    return Err(store_error(&StoreError::InvalidFile(format!(
                        "{} files; at most {} at once",
                        files.len(),
                        cove_proto::MAX_FILES
                    ))));
                }
                let (terminals, id) = (self.terminals.clone(), terminal.clone());
                let stored = tokio::task::spawn_blocking(move || terminals.store_files(&id, &files))
                    .await
                    .map_err(|e| error(ErrorCode::Internal, format!("cannot store the files: {e}")))?
                    .map_err(|e| store_error(&e))?;
                self.terminals
                    .paste(&terminal, &crate::terminal::files::quoted(&stored))
                    .await
                    .map_err(not_found)?;
                Response::Ok
            }
            Request::TerminalInput {
                terminal,
                text,
                keys,
            } => {
                if !self.terminals.exists(&terminal) {
                    return Err(error(
                        ErrorCode::NotFound,
                        format!("terminal {terminal} not found"),
                    ));
                }
                self.terminals
                    .type_in(&terminal, &text, &keys)
                    .await
                    .map_err(|code| error(code, format!("terminal {terminal} has ended")))?;
                Response::Ok
            }
            Request::TerminalScreen {
                terminal,
                scrollback,
            } => {
                let scrollback = usize::try_from(scrollback).unwrap_or(usize::MAX);
                let screen = self
                    .terminals
                    .screen(&terminal, scrollback)
                    .map_err(|code| error(code, format!("terminal {terminal} not found")))?;
                Response::TerminalScreen { screen }
            }
            // Answered `Ok` once the file is there to read; the server then issues the ticket `open_download` redeems.
            Request::Download { terminal, path } => {
                self.download_path(&terminal, &path).await?;
                Response::Ok
            }
            // Answered `Ok` for a terminal that exists; `open_forward` connects when the ticket is redeemed.
            Request::OpenForward { terminal, .. } => {
                if !self.terminals.exists(&terminal) {
                    return Err(error(
                        ErrorCode::NotFound,
                        format!("terminal {terminal} not found"),
                    ));
                }
                Response::Ok
            }
            Request::RestartCli { session } => done(self.handle(&session)?.restart_cli().await),
            Request::Recap { session, owner } => done(self.handle(&session)?.recap(owner).await),
            Request::RestartHost { notify, fresh } => {
                if let Some(to) = &notify
                    && !crate::deliver::allowed(caller, to)
                {
                    return Err(error(
                        ErrorCode::Forbidden,
                        format!("{by} may not ask to notify {to}"),
                    ));
                }
                // A program that cannot start would leave no host behind the restart.
                tokio::task::spawn_blocking(crate::restart::check_program)
                    .await
                    .map_err(|e| {
                        error(
                            ErrorCode::Internal,
                            format!("cannot check the program: {e}"),
                        )
                    })?
                    .map_err(|e| error(ErrorCode::Internal, e))?;
                self.restart
                    .send_replace(Some(crate::restart::Asked { notify, fresh }));
                Response::Ok
            }
            Request::KillProcess { session, pid } => {
                let cli = self
                    .handle(&session)?
                    .cli_process()
                    .await
                    .map_err(|e| session_error(&e))?
                    .and_then(|c| c.pid);
                let Some(cli) = cli else {
                    return Err(error(ErrorCode::NotFound, "no CLI runs for this session"));
                };
                if pid == cli {
                    return Err(error(
                        ErrorCode::Forbidden,
                        "this is the session's CLI; restart it instead",
                    ));
                }
                let sampler = self.processes.clone();
                let scan = Arc::clone(&self.ctx.procscan);
                let gone = tokio::task::spawn_blocking(move || {
                    // Only a process under this session's CLI: the client names a pid, the host decides.
                    if !sampler.tree(cli).iter().any(|p| p.pid == pid) {
                        return None;
                    }
                    Some(scan.end(pid))
                })
                .await
                .map_err(|e| error(ErrorCode::Internal, format!("cannot end the process: {e}")))?;
                match gone {
                    None => {
                        return Err(error(
                            ErrorCode::NotFound,
                            format!("process {pid} is not under this session's CLI"),
                        ));
                    }
                    Some(false) => {
                        return Err(error(
                            ErrorCode::Internal,
                            format!("process {pid} did not end"),
                        ));
                    }
                    Some(true) => Response::Ok,
                }
            }
            Request::ListFolders { path } => {
                let home = crate::folders::home_dir();
                crate::folders::list(path.as_deref(), &home)
                    .map_err(|e| error(ErrorCode::InvalidPath, e))?
            }
            Request::ListClaudeCodeSessions => self.list_claude_code().await?,
            Request::OpenClaudeCodeSession {
                claude_session,
                how,
            } => self.open_claude_code(claude_session, how).await?,
            Request::NodeStatus => Response::Node {
                node: self.node_state().await,
            },
            Request::NodeLogin { auth_key } => self.node_login(auth_key).await,
            Request::NodeLogout => self.node_logout().await,
        })
    }
}

/// A terminal's processes and files.
impl Daemon {
    /// The terminal's shell and every process under it; empty once the shell has ended.
    async fn terminal_processes(
        &self,
        terminal: &cove_proto::TerminalId,
    ) -> Result<Vec<cove_proto::ProcessInfo>, Refusal> {
        if !self.terminals.exists(terminal) {
            return Err(error(
                ErrorCode::NotFound,
                format!("terminal {terminal} not found"),
            ));
        }
        let Some((shell, _)) = self.terminals.pids(terminal) else {
            return Ok(Vec::new());
        };
        let sampler = Arc::clone(&self.processes);
        tokio::task::spawn_blocking(move || sampler.tree(shell))
            .await
            .map_err(|e| error(ErrorCode::Internal, format!("cannot read processes: {e}")))
    }

    /// The regular file `path` names for a download, a relative path taken from the terminal's folder.
    async fn download_path(
        &self,
        terminal: &cove_proto::TerminalId,
        path: &str,
    ) -> Result<std::path::PathBuf, Refusal> {
        let Some(cwd) = self.terminals.cwd(terminal) else {
            return Err(error(
                ErrorCode::NotFound,
                format!("terminal {terminal} not found"),
            ));
        };
        let wanted = path.to_owned();
        tokio::task::spawn_blocking(move || crate::terminal::files::download_path(&cwd, &wanted))
            .await
            .map_err(|e| error(ErrorCode::Internal, e.to_string()))?
            .map_err(|e| {
                let code = if e.kind() == std::io::ErrorKind::NotFound {
                    ErrorCode::NotFound
                } else {
                    ErrorCode::InvalidPath
                };
                error(code, format!("cannot download {path}: {e}"))
            })
    }
}

#[async_trait]
impl Handler for Daemon {
    async fn call(&self, caller: &Caller, req: Request) -> Response {
        self.dispatch(caller, req)
            .await
            .unwrap_or_else(Response::from)
    }

    async fn open_events(
        &self,
        _caller: &Caller,
        session: &SessionId,
        from: AttachFrom,
    ) -> Result<mpsc::Receiver<SessionEvent>, ErrorCode> {
        let handle = self.handle(session).map_err(|_| ErrorCode::NotFound)?;
        handle
            .subscribe(from)
            .await
            .map_err(|_| ErrorCode::NotFound)
    }

    async fn open_terminal(
        &self,
        _caller: &Caller,
        terminal: &cove_proto::TerminalId,
        cols: u16,
        rows: u16,
    ) -> Result<cove_net::Duplex, ErrorCode> {
        self.terminals.attach(terminal, cols, rows)
    }

    async fn open_forward(
        &self,
        _caller: &Caller,
        terminal: &cove_proto::TerminalId,
        port: u16,
    ) -> Result<cove_net::Duplex, ErrorCode> {
        if !self.terminals.exists(terminal) {
            return Err(ErrorCode::NotFound);
        }
        crate::terminal::ports::forward(port).await.map_err(|e| {
            tracing::info!(%terminal, port, error = %e, "cannot forward a port");
            ErrorCode::NotFound
        })
    }

    async fn open_download(
        &self,
        _caller: &Caller,
        terminal: &cove_proto::TerminalId,
        path: &str,
    ) -> Result<mpsc::Receiver<Vec<u8>>, ErrorCode> {
        let resolved = self
            .download_path(terminal, path)
            .await
            .map_err(|e| e.code)?;
        let opened = resolved.clone();
        tokio::task::spawn_blocking(move || crate::terminal::files::stream_file(&opened))
            .await
            .map_err(|_| ErrorCode::Internal)?
            .map_err(|e| {
                tracing::info!(%terminal, path = %resolved.display(), error = %e, "cannot download a file");
                ErrorCode::NotFound
            })
    }

    fn pushes(&self) -> broadcast::Receiver<ControlPush> {
        self.ctx.pushes.subscribe()
    }

    fn host(&self) -> Option<HostInfo> {
        let assigned = self
            .assigned_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        // Only the name control assigned: the requested one may belong to another machine (`-1`).
        Some(HostInfo {
            id: self.host_id.clone(),
            name: self.host_name.clone(),
            tailnet: assigned,
        })
    }
}
