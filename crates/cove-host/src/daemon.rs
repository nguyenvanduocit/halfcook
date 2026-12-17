//! The host daemon: answers cove requests over the unix socket and the tailnet.
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use cove_net::{AuthState, Caller, Handler, NetError, Node, ServerHandle, serve};
use cove_proto::{
    AttachFrom, ControlPush, ErrorCode, HostInfo, NodeAuth, NodeState, Request, Response,
    SessionEvent, SessionId, SessionProcesses, SessionStatus, TitleSource,
};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::eventlog::EventLog;
use crate::images::ImageStore;
use crate::launcher::Launcher;
use crate::peers::{Discovery, Peers};
use crate::procscan::ProcScan;
use crate::session::{HostCtx, SessionError, SessionHandle};
use crate::store::{Store, StoreError};

pub struct DaemonConfig {
    pub state_dir: PathBuf,
    pub launcher: Arc<dyn Launcher>,
    pub procscan: Arc<dyn ProcScan>,
    pub env: Vec<(String, String)>,
    pub idle: Duration,
    /// This machine's name in messages to the owner.
    pub host_name: String,
    /// Tailscale node name (`cove-host-<machine>`); `None` serves the unix socket only.
    pub node_name: Option<String>,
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
        for h in handles {
            h.shutdown().await;
        }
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
    });
    // What the CLI offers is known before any session starts.
    let probe = daemon.ctx.clone();
    tokio::spawn(async move {
        if let Some(init) = probe.launcher.initialize().await {
            probe.keep_claude_models(&init);
        }
    });
    let records = daemon.ctx.store().all_sessions();
    for record in records {
        let id = record.info.id.clone();
        match EventLog::open(&cfg.state_dir, &id) {
            Ok(log) => {
                daemon
                    .sessions()
                    .insert(id, SessionHandle::spawn(daemon.ctx.clone(), record, log));
            }
            Err(e) => tracing::error!(session = %id, error = %e, "cannot open the session log"),
        }
    }
    let server = serve(daemon.clone(), None, Some(&socket_path(&cfg.state_dir))).await?;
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
    Ok(DaemonHandle {
        daemon,
        server,
        mcp,
    })
}

/// Runs until SIGINT or SIGTERM (Ctrl+C, Ctrl+Break or the console closing on Windows).
pub async fn run(cfg: DaemonConfig) -> Result<(), DaemonError> {
    let handle = start(cfg).await?;
    stop_signal().await?;
    tracing::info!("stopping");
    handle.stop().await;
    Ok(())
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

fn error(code: ErrorCode, message: impl Into<String>) -> Response {
    Response::Error {
        code,
        message: message.into(),
    }
}

fn store_error(e: &StoreError) -> Response {
    let code = match e {
        StoreError::InvalidPath { .. } => ErrorCode::InvalidPath,
        // Clients older than files know no code of their own for a bad attachment.
        StoreError::InvalidImage(_) | StoreError::InvalidFile(_) => ErrorCode::InvalidImage,
        StoreError::NotFound(_) => ErrorCode::NotFound,
        _ => ErrorCode::Internal,
    };
    error(code, e.to_string())
}

fn session_error(e: &SessionError) -> Response {
    match e {
        SessionError::NoSuchRequest(_)
        | SessionError::WrongKind(..)
        | SessionError::NoSuchQueued(_) => error(ErrorCode::NotFound, e.to_string()),
        SessionError::InvalidImage(_) | SessionError::InvalidFile(_) => {
            error(ErrorCode::InvalidImage, e.to_string())
        }
        SessionError::Store(s) => store_error(s),
        SessionError::Account(_) => error(ErrorCode::Forbidden, e.to_string()),
        SessionError::Claude(_) | SessionError::Closed => error(ErrorCode::Internal, e.to_string()),
    }
}

fn done(r: Result<(), SessionError>) -> Response {
    r.map_or_else(|e| session_error(&e), |()| Response::Ok)
}

impl Daemon {
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, SessionHandle>> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn handle(&self, id: &SessionId) -> Result<SessionHandle, Response> {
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

    /// Queues a delivered prompt. When the session was idle, answers once its status has moved
    /// (the turn started, or failed to), so a status read right after `send` never sees the idle
    /// state from before the message. A busy session answers at once.
    async fn deliver(
        &self,
        session: &SessionId,
        prompt: String,
        files: Vec<cove_proto::FileInput>,
    ) -> Result<Response, Response> {
        let handle = self.handle(session)?;
        let mut pushes = self.ctx.pushes.subscribe();
        handle
            .prompt(prompt, vec![], files)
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
            match serve(daemon.clone(), Some(waiting), None).await {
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
            );
        }
        let state = self.node_state().await;
        if let (NodeAuth::NeedsLogin, Some(key)) = (state.state, auth_key) {
            self.stop_tailnet().await;
            if let Err(e) = self.start_tailnet(Some(key)).await {
                return error(ErrorCode::Internal, e.to_string());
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
            );
        }
        self.stop_tailnet().await;
        if let Err(e) = std::fs::remove_file(Node::key_file(&self.state_dir))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return error(ErrorCode::Internal, e.to_string());
        }
        if let Err(e) = self.start_tailnet(None).await {
            return error(ErrorCode::Internal, e.to_string());
        }
        Response::Node {
            node: self.node_state().await,
        }
    }

    async fn delete_project(&self, project: &cove_proto::ProjectId) -> Response {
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
            );
        }
        for r in &records {
            let handle = self.sessions().remove(&r.info.id);
            if let Some(h) = handle {
                h.shutdown().await;
            }
        }
        match self.ctx.store().delete_project(project) {
            Ok(()) => Response::Ok,
            Err(e) => store_error(&e),
        }
    }

    pub(crate) async fn dispatch(
        &self,
        caller: &Caller,
        req: Request,
    ) -> Result<Response, Response> {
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
                }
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
            Request::DeleteProject { project } => self.delete_project(&project).await,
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
            } => {
                let record = self
                    .ctx
                    .store()
                    .create_session(&project, title, mode, model, effort)
                    .map_err(|e| store_error(&e))?;
                let log = EventLog::open(&self.state_dir, &record.info.id)
                    .map_err(|e| store_error(&e))?;
                let info = record.info.clone();
                self.sessions().insert(
                    info.id.clone(),
                    SessionHandle::spawn(self.ctx.clone(), record, log),
                );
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
                done(self.handle(&session)?.archive(archived).await)
            }
            Request::DeleteSession { session } => {
                let handle = self.handle(&session)?;
                handle.shutdown().await;
                self.sessions().remove(&session);
                let project = self
                    .ctx
                    .store()
                    .session(&session)
                    .map(|r| r.info.project_id);
                self.ctx
                    .store()
                    .delete_session(&session)
                    .map_err(|e| store_error(&e))?;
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
                    .get(&session, &file)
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
                let (media_type, bytes) =
                    crate::images::read_file(std::path::Path::new(&project), &path)
                        .map_err(|e| store_error(&e))?;
                Response::Image {
                    media_type,
                    data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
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
            } => {
                if !crate::deliver::allowed(caller, &from) {
                    return Err(error(
                        ErrorCode::Forbidden,
                        format!("{by} may not send as {from}"),
                    ));
                }
                let prompt = crate::deliver::prompt_text(&from, &text);
                self.deliver(&session, prompt, files).await?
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
                        SessionProcesses {
                            cli_version: cli.version,
                            processes,
                        }
                    }
                    None => SessionProcesses::default(),
                };
                Response::Processes { processes }
            }
            Request::ListTerminals { .. }
            | Request::OpenTerminal { .. }
            | Request::AttachTerminal { .. }
            | Request::ResizeTerminal { .. }
            | Request::CloseTerminal { .. }
            | Request::TerminalProcesses { .. }
            | Request::TerminalPorts { .. }
            | Request::UploadToTerminal { .. }
            | Request::Download { .. }
            | Request::OpenForward { .. } => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "terminals are not available on this host yet",
                ));
            }
            Request::RestartCli { session } => done(self.handle(&session)?.restart_cli().await),
            Request::ListFolders { path } => {
                let home = crate::folders::home_dir();
                crate::folders::list(path.as_deref(), &home)
                    .map_err(|e| error(ErrorCode::InvalidPath, e))?
            }
            Request::NodeStatus => Response::Node {
                node: self.node_state().await,
            },
            Request::NodeLogin { auth_key } => self.node_login(auth_key).await,
            Request::NodeLogout => self.node_logout().await,
        })
    }
}

#[async_trait]
impl Handler for Daemon {
    async fn call(&self, caller: &Caller, req: Request) -> Response {
        self.dispatch(caller, req).await.unwrap_or_else(|e| e)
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
