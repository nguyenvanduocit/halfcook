//! What agents can do to each other on any cove host: query, send, watch, read.
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use cove_net::{Caller, Control, Handler as _, NetError};
use cove_proto::{
    AgentAddr, ControlPush, ErrorCode, FileInput, NewChild, PermissionMode, Priority, Project,
    ProjectId,
    Request, Response, SessionId, SessionInfo, SessionLink, SessionStatus,
};
use serde::Serialize;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

use futures_util::future::join_all;
use query::{
    Archived, HostFailure, Page, PageRequest, ProjectEntry, ProjectQuery, SessionEntry,
    SessionQuery,
};

use crate::daemon::Daemon;

/// Where the daemon serves the agents' MCP endpoint: loopback, next to the tailnet port 7443.
pub const MCP_ADDR: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 7444));

/// Why an agent operation failed; `Display` is the text the tool shows.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("host {0} is unreachable or too old")]
    Unreachable(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    BadInput(String),
    #[error("{1}")]
    Host(ErrorCode, String),
}

impl AgentError {
    fn from_host(code: ErrorCode, message: String) -> AgentError {
        match code {
            ErrorCode::NotFound => AgentError::NotFound(message),
            code => AgentError::Host(code, message),
        }
    }
}

mod notice;
pub mod query;
mod render;
pub mod terminals;

use notice::Notice;

/// One cove host as `hosts` lists it.
#[derive(Debug, Clone, Serialize)]
pub struct HostEntry {
    pub name: String,
    pub is_self: bool,
    pub reachable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Whoami {
    pub address: String,
    pub host: String,
    pub project: Option<ProjectId>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WaitOutcome {
    pub status: SessionStatus,
    pub timed_out: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Transcript {
    pub text: String,
    /// Pass back as `before_seq` for older turns; `None` when nothing was returned.
    pub before_seq: Option<u64>,
}

/// What `watch` answers: the watched session's status when the watch began.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Watching {
    pub status: SessionStatus,
}

/// Status pushes of one host, and for a peer, whether its connection is still up.
struct Subscription {
    pushes: broadcast::Receiver<ControlPush>,
    connected: Option<watch::Receiver<Option<Arc<Control>>>>,
}

/// How long a watch lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Span {
    /// Until the session next has nothing running (`send` with `watch`).
    Turn,
    /// Until `unwatch`, or until the watcher or the watched session is gone.
    Open,
}

/// A watch's (watcher, watched) pair.
type WatchKey = (AgentAddr, AgentAddr);

/// One running watch: its id, how long it lasts, its task.
type RunningWatch = (u64, Span, JoinHandle<()>);

/// The running watches of this host's agents, one per (watcher, watched) pair.
#[derive(Default)]
pub struct Watches {
    next: AtomicU64,
    running: Mutex<HashMap<WatchKey, RunningWatch>>,
}

impl Watches {
    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<WatchKey, RunningWatch>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether an open watch already covers `key`.
    fn open(&self, key: &WatchKey) -> bool {
        self.running()
            .get(key)
            .is_some_and(|(_, span, task)| *span == Span::Open && !task.is_finished())
    }

    /// Runs `task` as the watch of `key`, ending the one it replaces.
    fn start(&self, key: WatchKey, span: Span, task: impl FnOnce(u64) -> JoinHandle<()>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        if let Some((_, _, old)) = self.running().insert(key, (id, span, task(id))) {
            old.abort();
        }
    }

    /// Forgets watch `id` of `key` once it ended on its own; a newer watch of `key` stays.
    fn ended(&self, key: &WatchKey, id: u64) {
        let mut running = self.running();
        if running.get(key).is_some_and(|(cur, _, _)| *cur == id) {
            running.remove(key);
        }
    }

    fn stop(&self, key: &WatchKey) -> bool {
        match self.running().remove(key) {
            Some((_, _, task)) => {
                task.abort();
                true
            }
            None => false,
        }
    }
}

impl Drop for Watches {
    fn drop(&mut self) {
        for (_, _, task) in self.running().values() {
            task.abort();
        }
    }
}

/// Every agent operation, run as cove requests against this host or a peer host.
#[derive(Clone)]
pub struct Agents {
    daemon: Weak<Daemon>,
}

/// A watcher: only a session can take a notice as a prompt.
fn watcher(me: &AgentAddr) -> Result<AgentAddr, AgentError> {
    match me.session {
        Some(_) => Ok(me.clone()),
        None => Err(AgentError::BadInput(
            "only a session can watch: notices arrive as its prompts; use `wait` instead".into(),
        )),
    }
}

fn session_of(addr: &AgentAddr) -> Result<SessionId, AgentError> {
    addr.session
        .clone()
        .ok_or_else(|| AgentError::BadInput(format!("{addr} names a host, not a session")))
}

fn paged<T>(
    items: Vec<T>,
    req: &PageRequest,
    failed_hosts: Vec<HostFailure>,
) -> Result<Page<T>, AgentError> {
    let (items, total, next_cursor) = query::page(items, req).map_err(AgentError::BadInput)?;
    Ok(Page {
        items,
        total,
        next_cursor,
        failed_hosts,
    })
}

fn unexpected(r: &Response) -> AgentError {
    AgentError::Host(ErrorCode::Internal, format!("unexpected answer: {r:?}"))
}

impl Agents {
    #[must_use]
    pub fn new(daemon: Weak<Daemon>) -> Agents {
        Agents { daemon }
    }

    fn daemon(&self) -> Result<Arc<Daemon>, AgentError> {
        self.daemon
            .upgrade()
            .ok_or_else(|| AgentError::Host(ErrorCode::Internal, "the host is stopping".into()))
    }

    /// This host's name in agent addresses.
    pub async fn self_name(&self) -> Result<String, AgentError> {
        Ok(self.daemon()?.self_name().await)
    }

    /// Runs `req` on `host`: this host's own dispatch, or the peer's control connection.
    async fn call(&self, host: &str, req: Request) -> Result<Response, AgentError> {
        let d = self.daemon()?;
        let resp = if host == d.self_name().await {
            d.dispatch(&Caller::Local, req)
                .await
                .unwrap_or_else(Response::from)
        } else {
            let c = d.peers().control(d.node().await, host).await?;
            let reach = d.peers().reach_timeout();
            // A delivery to an idle session answers once Claude has started there.
            let limit = match req {
                Request::Deliver { .. } => reach + crate::deliver::START_WAIT,
                _ => reach,
            };
            match tokio::time::timeout(limit, c.call(req)).await {
                Ok(Ok(r)) => r,
                Ok(Err(NetError::Refused { code, message })) => {
                    return Err(AgentError::from_host(code, message));
                }
                Ok(Err(_)) | Err(_) => return Err(AgentError::Unreachable(host.to_owned())),
            }
        };
        match resp {
            Response::Error { code, message } => Err(AgentError::from_host(code, message)),
            r => Ok(r),
        }
    }

    async fn subscribe(&self, host: &str) -> Result<Subscription, AgentError> {
        let d = self.daemon()?;
        if host == d.self_name().await {
            return Ok(Subscription {
                pushes: d.pushes(),
                connected: None,
            });
        }
        let r = d.peers().connection(d.node().await, host).await?;
        Ok(Subscription {
            pushes: r.pushes(),
            connected: Some(r.connected()),
        })
    }

    /// The caller's own address, plus its project and title when it is a session.
    pub async fn whoami(&self, me: &AgentAddr) -> Result<Whoami, AgentError> {
        let info = match me.session {
            Some(_) => Some(self.status(me).await?),
            None => None,
        };
        Ok(Whoami {
            address: me.to_string(),
            host: me.host.clone(),
            project: info.as_ref().map(|i| i.project_id.clone()),
            title: info.map(|i| i.title),
        })
    }

    /// The address of the session `link` names: its host ID becomes the name that host answers to. A host
    /// older than host IDs is linked by that name already.
    pub async fn locate(&self, link: &SessionLink) -> Result<AgentAddr, AgentError> {
        let d = self.daemon()?;
        let me = d.self_name().await;
        let at = |host: String| AgentAddr {
            host,
            session: Some(link.session.clone()),
        };
        if link.host_id == d.host_id() || link.host_id == me {
            return Ok(at(me));
        }
        let node = d.node().await;
        let others = d.peers().hosts(node.as_deref(), &me).await;
        if others.contains(&link.host_id) {
            return Ok(at(link.host_id.clone()));
        }
        let probes = others.into_iter().map(|name| {
            let (d, node) = (d.clone(), node.clone());
            async move {
                let id = d
                    .peers()
                    .control(node, &name)
                    .await
                    .ok()?
                    .host()?
                    .id
                    .clone();
                (id == link.host_id).then_some(name)
            }
        });
        join_all(probes)
            .await
            .into_iter()
            .flatten()
            .next()
            .map(at)
            .ok_or_else(|| AgentError::Unreachable(link.host_id.clone()))
    }

    /// This host and every discovered cove host, with whether each answered just now.
    pub async fn hosts(&self) -> Result<Vec<HostEntry>, AgentError> {
        let d = self.daemon()?;
        let me = d.self_name().await;
        let node = d.node().await;
        let others = d.peers().hosts(node.as_deref(), &me).await;
        let mut out = vec![HostEntry {
            name: me,
            is_self: true,
            reachable: true,
        }];
        let probes = others.into_iter().map(|name| {
            let (d, node) = (d.clone(), node.clone());
            async move {
                let reachable = d.peers().control(node, &name).await.is_ok();
                HostEntry {
                    name,
                    is_self: false,
                    reachable,
                }
            }
        });
        out.extend(join_all(probes).await);
        Ok(out)
    }

    /// Hosts a query covers: `hosts` when given, else this host and every discovered one.
    async fn targets(&self, hosts: &[String]) -> Result<Vec<String>, AgentError> {
        if !hosts.is_empty() {
            let mut hosts = hosts.to_vec();
            hosts.sort();
            hosts.dedup();
            return Ok(hosts);
        }
        let d = self.daemon()?;
        let me = d.self_name().await;
        let node = d.node().await;
        let others = d.peers().hosts(node.as_deref(), &me).await;
        Ok(std::iter::once(me).chain(others).collect())
    }

    /// Runs `ask` on every host at once; the hosts that failed are named, the rest still count.
    async fn gather<T, F, Fut>(
        &self,
        hosts: &[String],
        ask: F,
    ) -> Result<(Vec<T>, Vec<HostFailure>), AgentError>
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = Result<Vec<T>, AgentError>>,
    {
        let hosts = self.targets(hosts).await?;
        let answers = join_all(hosts.into_iter().map(|host| {
            let answer = ask(host.clone());
            async move { (host, answer.await) }
        }))
        .await;
        let (mut items, mut failed) = (vec![], vec![]);
        for (host, answer) in answers {
            match answer {
                Ok(v) => items.extend(v),
                Err(e) => failed.push(HostFailure {
                    host,
                    error: e.to_string(),
                }),
            }
        }
        Ok((items, failed))
    }

    async fn projects(&self, host: &str) -> Result<Vec<Project>, AgentError> {
        match self.call(host, Request::ListProjects).await? {
            Response::Projects { projects, .. } => Ok(projects),
            r => Err(unexpected(&r)),
        }
    }

    /// The sessions of one host, of the projects in `only` (every project when empty).
    async fn host_sessions(
        &self,
        host: String,
        include_archived: bool,
        only: &[ProjectId],
    ) -> Result<Vec<SessionEntry>, AgentError> {
        let projects = self
            .projects(&host)
            .await?
            .into_iter()
            .filter(|p| only.is_empty() || only.contains(&p.id));
        let lists = join_all(projects.map(|p| {
            let req = Request::ListSessions {
                project: p.id.clone(),
                include_archived,
            };
            let host = &host;
            async move { (p, self.call(host, req).await) }
        }))
        .await;
        let mut out = vec![];
        for (project, answer) in lists {
            let sessions = match answer {
                Ok(Response::Sessions { sessions }) => sessions,
                // Deleted after it was listed.
                Err(AgentError::NotFound(_)) => continue,
                Ok(r) => return Err(unexpected(&r)),
                Err(e) => return Err(e),
            };
            out.extend(sessions.into_iter().map(|session| {
                SessionEntry {
                    address: AgentAddr {
                        host: host.clone(),
                        session: Some(session.id.clone()),
                    }
                    .to_string(),
                    host: host.clone(),
                    project_name: project.name.clone(),
                    session,
                }
            }));
        }
        Ok(out)
    }

    /// Projects of `hosts` (every host when empty) that `q` matches, one page of them.
    pub async fn query_projects(
        &self,
        hosts: &[String],
        q: &ProjectQuery,
        page: &PageRequest,
    ) -> Result<Page<ProjectEntry>, AgentError> {
        let (all, failed) = self
            .gather(hosts, |host| async move {
                Ok(self
                    .projects(&host)
                    .await?
                    .into_iter()
                    .map(|project| ProjectEntry {
                        host: host.clone(),
                        project,
                    })
                    .collect())
            })
            .await?;
        paged(query::projects(all, q), page, failed)
    }

    /// Sessions of `hosts` (every host when empty) that `q` matches, one page of them.
    pub async fn query_sessions(
        &self,
        hosts: &[String],
        q: &SessionQuery,
        page: &PageRequest,
    ) -> Result<Page<SessionEntry>, AgentError> {
        let archived = q.archived != Archived::Exclude;
        let (all, failed) = self
            .gather(hosts, |host| {
                self.host_sessions(host, archived, &q.projects)
            })
            .await?;
        paged(query::sessions(all, q), page, failed)
    }

    pub async fn create_project(
        &self,
        host: &str,
        name: &str,
        path: &str,
        create_dir: bool,
    ) -> Result<ProjectEntry, AgentError> {
        let req = Request::CreateProject {
            name: name.to_owned(),
            path: path.to_owned(),
            create_dir,
        };
        match self.call(host, req).await? {
            Response::Project { project } => Ok(ProjectEntry {
                host: host.to_owned(),
                project,
            }),
            r => Err(unexpected(&r)),
        }
    }

    /// Deletes a project and its sessions; the host refuses while one of them is busy.
    pub async fn delete_project(&self, host: &str, project: ProjectId) -> Result<(), AgentError> {
        self.call(host, Request::DeleteProject { project })
            .await
            .map(drop)
    }

    /// Creates a session; with `parent`, a child of that session on the same host (`project` is then ignored).
    pub async fn create_session(
        &self,
        host: &str,
        project: ProjectId,
        title: Option<String>,
        mode: PermissionMode,
        parent: Option<NewChild>,
    ) -> Result<AgentAddr, AgentError> {
        match self
            .call(
                host,
                Request::CreateSession {
                    project,
                    title,
                    mode,
                    model: None,
                    effort: None,
                    parent,
                },
            )
            .await?
        {
            Response::Session { session } => Ok(AgentAddr {
                host: host.to_owned(),
                session: Some(session.id),
            }),
            r => Err(unexpected(&r)),
        }
    }

    /// Files a Cove problem report from `me`: a new session, in bypass mode, in the project the one host that takes
    /// reports names (`cove-host self-improve`), prompted with `text` signed `me`, this host's logs, metrics and
    /// `me`'s recent turns, and the files at `paths`. Returns the new session's address.
    pub async fn self_improve(
        &self,
        me: &AgentAddr,
        text: &str,
        title: Option<String>,
        paths: &[String],
    ) -> Result<AgentAddr, AgentError> {
        let given = crate::files::read_attachments(paths)?;
        let (host, project) = self.report_target().await?;
        let d = self.daemon()?;
        let parts =
            crate::improve::collect::host_parts(self, me, d.state_dir(), d.claude_env()).await;
        // The caller's files and the report's text share the budget with the host's parts.
        let fixed = given.iter().fold(text.len(), |n, f| {
            n.saturating_add(f.data_base64.len() / 4 * 3)
        });
        let (mut parts, cut) = crate::improve::report::fit(parts, fixed, cove_proto::FILE_BUDGET)
            .map_err(|size| {
            AgentError::BadInput(format!(
                "the report is {} MB even with the log and transcript cut; attach fewer files",
                size / (1024 * 1024)
            ))
        })?;
        if !cut.is_empty() {
            parts.push(crate::improve::report::Part::text(
                "trimmed.txt",
                cut.join("\n"),
            ));
        }
        let mut files: Vec<FileInput> = parts
            .into_iter()
            .map(|p| FileInput {
                name: p.name,
                data_base64: base64::Engine::encode(
                    &base64::engine::general_purpose::STANDARD,
                    p.bytes,
                ),
            })
            .collect();
        files.extend(given);
        let heading = title.unwrap_or_else(|| text.lines().next().unwrap_or_default().to_owned());
        let heading: String = heading.trim().chars().take(60).collect();
        let to = self
            .create_session(
                &host,
                project,
                Some(format!("self-improve: {heading}")),
                PermissionMode::BypassPermissions,
                None,
            )
            .await?;
        let prompt = format!(
            "{text}\n\n---\nYou are working on Cove's code. This report came from {me}; reply to it with \
             mcp__cove__send when you need more or have a fix to try."
        );
        if let Err(e) = self.deliver(me, &to, &prompt, &files).await {
            // A report that never arrived leaves no empty session behind; the delivery's error is the one to tell.
            if let Err(cleanup) = self.delete_session(&to).await {
                tracing::warn!(%to, %cleanup, "could not delete the report session that got no report");
            }
            return Err(e);
        }
        Ok(to)
    }

    /// The one host that takes Cove problem reports, and its project for them.
    async fn report_target(&self) -> Result<(String, ProjectId), AgentError> {
        let hosts = self.targets(&[]).await?;
        let asked = hosts.into_iter().map(|host| async move {
            match self.call(&host, Request::SelfImproveTarget).await {
                Ok(Response::SelfImproveTarget {
                    project: Some(project),
                }) => Some((host, project)),
                // No project set, too old to know reports, or not answering: not a target.
                _ => None,
            }
        });
        let mut found: Vec<(String, ProjectId)> =
            join_all(asked).await.into_iter().flatten().collect();
        match found.len() {
            0 => Err(AgentError::NotFound(
                "no cove host takes Cove problem reports; on the Mac that has the cove checkout, run \
                 `cove-host self-improve <path to the checkout>`"
                    .into(),
            )),
            1 => found.pop().ok_or_else(|| AgentError::NotFound("no report target".into())),
            _ => Err(AgentError::BadInput(format!(
                "more than one host takes Cove problem reports ({}); run `cove-host self-improve off` on all but one",
                found.iter().map(|(h, _)| h.as_str()).collect::<Vec<_>>().join(", ")
            ))),
        }
    }

    pub async fn rename_session(&self, target: &AgentAddr, title: &str) -> Result<(), AgentError> {
        let req = Request::RenameSession {
            session: session_of(target)?,
            title: title.to_owned(),
        };
        self.call(&target.host, req).await.map(drop)
    }

    pub async fn archive_session(
        &self,
        target: &AgentAddr,
        archived: bool,
    ) -> Result<(), AgentError> {
        let req = Request::ArchiveSession {
            session: session_of(target)?,
            archived,
        };
        self.call(&target.host, req).await.map(drop)
    }

    /// Stops a session and deletes it with its history.
    pub async fn delete_session(&self, target: &AgentAddr) -> Result<(), AgentError> {
        let req = Request::DeleteSession {
            session: session_of(target)?,
        };
        self.call(&target.host, req).await.map(drop)
    }

    /// Queues `text` with `files` as a prompt of `to`, signed `from`. Returns once the target host accepted it.
    /// With `watch`, `from` hears what happens to `to` until it next has nothing running.
    pub async fn send(
        &self,
        from: &AgentAddr,
        to: &AgentAddr,
        text: &str,
        files: &[FileInput],
        priority: Priority,
        watch: bool,
    ) -> Result<(), AgentError> {
        if !watch {
            return self.deliver_as(from, to, text, files, priority).await;
        }
        let key = (watcher(from)?, to.clone());
        if self.daemon()?.watches().open(&key) {
            return self.deliver_as(from, to, text, files, priority).await;
        }
        // Subscribed before the message goes out, so a turn that fails at once is still heard. `seen` is read before
        // too, so the first notice's span holds the message and everything the session does about it.
        let sub = self.subscribe(&to.host).await?;
        let before = self.status(to).await?;
        let mut seen = self.last_seq(to).await?;
        self.deliver_as(from, to, text, files, priority).await?;
        // The message starts an idle session; a busy one takes it after what it is doing.
        let prev = match before.status {
            SessionStatus::Idle => SessionStatus::Running,
            s => s,
        };
        if prev == SessionStatus::WaitingForUser {
            self.notify(&key.0, &key.1, Notice::NeedsAnswer, &mut seen)
                .await?;
        }
        self.follow(key, sub, before.project_id, prev, seen, Span::Turn)
            .await
    }

    /// Queues a message in `to`'s session.
    async fn deliver(
        &self,
        from: &AgentAddr,
        to: &AgentAddr,
        text: &str,
        files: &[FileInput],
    ) -> Result<(), AgentError> {
        self.deliver_as(from, to, text, files, Priority::Later)
            .await
    }

    async fn deliver_as(
        &self,
        from: &AgentAddr,
        to: &AgentAddr,
        text: &str,
        files: &[FileInput],
        priority: Priority,
    ) -> Result<(), AgentError> {
        // A host older than files ignores them in a delivery, so it is asked first. `GetFile` came with them: a
        // host that answers it (a missing file is an answer) stores what a delivery carries.
        if !files.is_empty() {
            let probe = Request::GetFile {
                session: session_of(to)?,
                file: cove_proto::FileId("0".repeat(16)),
            };
            if let Err(AgentError::Host(ErrorCode::Unsupported, _)) =
                self.call(&to.host, probe).await
            {
                return Err(AgentError::BadInput(format!(
                    "host {} is too old to receive files; update its cove-host, or send the text alone",
                    to.host
                )));
            }
        }
        let req = Request::Deliver {
            session: session_of(to)?,
            from: from.clone(),
            text: text.to_owned(),
            files: files.to_vec(),
            priority,
        };
        self.call(&to.host, req).await.map(drop)
    }

    /// `me` hears every change of `target` worth acting on (finished, error, waiting for an answer,
    /// stopped, connection lost and back) as a prompt, until `unwatch`.
    pub async fn watch(&self, me: &AgentAddr, target: &AgentAddr) -> Result<Watching, AgentError> {
        let key = (watcher(me)?, target.clone());
        let sub = self.subscribe(&target.host).await?;
        let info = self.status(target).await?;
        let status = info.status;
        let seen = self.last_seq(target).await?;
        self.follow(key, sub, info.project_id, status, seen, Span::Open)
            .await?;
        Ok(Watching { status })
    }

    /// Ends `me`'s watch of `target`; `false` when there was none.
    pub fn unwatch(&self, me: &AgentAddr, target: &AgentAddr) -> Result<bool, AgentError> {
        Ok(self.daemon()?.watches().stop(&(me.clone(), target.clone())))
    }

    async fn follow(
        &self,
        key: WatchKey,
        sub: Subscription,
        project: ProjectId,
        prev: SessionStatus,
        seen: u64,
        span: Span,
    ) -> Result<(), AgentError> {
        let d = self.daemon()?;
        let this = self.clone();
        let k = key.clone();
        d.watches().start(key, span, move |id| {
            tokio::spawn(async move {
                this.run_watch(&k, sub, &project, prev, seen, span).await;
                if let Ok(d) = this.daemon() {
                    d.watches().ended(&k, id);
                }
            })
        });
        Ok(())
    }

    /// Turns `target`'s status pushes and its host's connection into notices for `me`. `seen`: the last seq of
    /// `target` that `me` has heard about.
    async fn run_watch(
        &self,
        (me, target): &WatchKey,
        sub: Subscription,
        project: &ProjectId,
        mut prev: SessionStatus,
        mut seen: u64,
        span: Span,
    ) {
        let Ok(id) = session_of(target) else { return };
        let Subscription {
            mut pushes,
            mut connected,
        } = sub;
        let mut up = true;
        loop {
            let link = async {
                match connected.as_mut() {
                    Some(rx) => rx.changed().await.ok().map(|()| rx.borrow().is_some()),
                    None => std::future::pending().await,
                }
            };
            let notice = tokio::select! {
                now = link => match now {
                    None => return,
                    Some(now) if now == up => None,
                    Some(false) => {
                        up = false;
                        Some(Notice::Lost)
                    }
                    Some(true) => {
                        up = true;
                        match self.status(target).await {
                            Ok(info) => {
                                prev = info.status;
                                Some(Notice::Back(info.status))
                            }
                            Err(AgentError::NotFound(_)) => return,
                            Err(_) => None,
                        }
                    }
                },
                push = pushes.recv() => match push {
                    Ok(ControlPush::StatusChanged { session, status, reason, .. }) if session == id => {
                        let n = notice::on_status(prev, status, reason);
                        prev = status;
                        n
                    }
                    // A session of its project was added or deleted: maybe the watched one.
                    Ok(ControlPush::SessionsChanged { project: p }) if p == *project => {
                        match self.status(target).await {
                            Err(AgentError::NotFound(_)) => return,
                            _ => None,
                        }
                    }
                    Ok(_) => None,
                    Err(broadcast::error::RecvError::Lagged(_)) => match self.status(target).await {
                        Ok(info) => {
                            let n = notice::on_status(prev, info.status, None);
                            prev = info.status;
                            n
                        }
                        Err(_) => None,
                    },
                    Err(broadcast::error::RecvError::Closed) => return,
                },
            };
            let Some(n) = notice else { continue };
            if self.notify(me, target, n, &mut seen).await.is_err() {
                // The watcher is gone, or its own host is stopping.
                return;
            }
            if span == Span::Turn && n.ends_turn() {
                return;
            }
        }
    }

    /// Delivers `notice` about `target` to `me`, signed by this host. A notice that carries an outcome sums up
    /// `target`'s events after `seen` and moves `seen` past them; the others leave it, so a reply that arrives
    /// around a lost connection still counts.
    async fn notify(
        &self,
        me: &AgentAddr,
        target: &AgentAddr,
        n: Notice,
        seen: &mut u64,
    ) -> Result<(), AgentError> {
        let outcome = match (n.carries_outcome(), &me.session) {
            (true, Some(watcher)) => match self.since(target, *seen).await {
                Ok(window) => {
                    if let Some(last) = window.last() {
                        *seen = last.seq;
                    }
                    Some(render::notice_outcome(&window, watcher))
                }
                Err(e) => {
                    tracing::warn!(%target, %e, "could not read the events a notice sums up");
                    None
                }
            },
            _ => None,
        };
        let host = AgentAddr {
            host: self.self_name().await?,
            session: None,
        };
        self.deliver(&host, me, &n.text(target, outcome.as_ref()), &[])
            .await
    }

    /// Settles a restart once this host is back: sends each message it owes, signed by this host. A target
    /// whose host does not answer yet (the tailnet comes up after the socket) is tried again for a minute.
    pub fn announce_restart(&self, pending: crate::restart::Pending) {
        let this = self.clone();
        tokio::spawn(async move {
            let Ok(host) = this.self_name().await else {
                return;
            };
            let program = crate::restart::program();
            let from = AgentAddr {
                host: host.clone(),
                session: None,
            };
            for (to, text) in
                crate::restart::notices(&pending, &host, &program, crate::restart::now_ms())
            {
                let (this, from) = (this.clone(), from.clone());
                tokio::spawn(async move {
                    for _ in 0..30 {
                        match this.deliver(&from, &to, &text, &[]).await {
                            Ok(()) => return,
                            Err(e) => {
                                tracing::warn!(%to, error = %e, "restart notice not delivered yet");
                                tokio::time::sleep(Duration::from_secs(2)).await;
                            }
                        }
                    }
                    tracing::error!(%to, "restart notice not delivered");
                });
            }
        });
    }

    /// Restarts cove-host on `host`; once back it messages `me`, when `me` is a session. `fresh` stops the CLIs
    /// instead of keeping them running.
    pub async fn restart_host(&self, me: &AgentAddr, host: &str, fresh: bool) -> Result<(), AgentError> {
        let notify = me.session.is_some().then(|| me.clone());
        self.call(host, Request::RestartHost { notify, fresh })
            .await
            .map(drop)
    }

    pub async fn status(&self, target: &AgentAddr) -> Result<SessionInfo, AgentError> {
        let id = session_of(target)?;
        self.host_sessions(target.host.clone(), true, &[])
            .await?
            .into_iter()
            .map(|e| e.session)
            .find(|s| s.id == id)
            .ok_or_else(|| AgentError::NotFound(format!("session {target} not found")))
    }

    /// Returns when `target`'s status is one of `until` (empty: anything but Running), or at `timeout`.
    pub async fn wait(
        &self,
        target: &AgentAddr,
        until: Vec<SessionStatus>,
        timeout: Duration,
    ) -> Result<WaitOutcome, AgentError> {
        let id = session_of(target)?;
        let Subscription {
            mut pushes,
            mut connected,
        } = self.subscribe(&target.host).await?;
        let status = self.status(target).await?.status;
        if render::reached(status, &until) {
            return Ok(WaitOutcome {
                status,
                timed_out: false,
            });
        }
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        let gone = AgentError::Unreachable(target.host.clone());
        loop {
            let dropped = async {
                match connected.as_mut() {
                    Some(rx) => drop(rx.wait_for(Option::is_none).await),
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                () = &mut deadline => {
                    let status = self.status(target).await?.status;
                    return Ok(WaitOutcome { status, timed_out: !render::reached(status, &until) });
                }
                () = dropped => return Err(gone),
                push = pushes.recv() => match push {
                    Ok(ControlPush::StatusChanged { session, status, .. }) if session == id => {
                        if render::reached(status, &until) {
                            return Ok(WaitOutcome { status, timed_out: false });
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let status = self.status(target).await?.status;
                        if render::reached(status, &until) {
                            return Ok(WaitOutcome { status, timed_out: false });
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => return Err(gone),
                },
            }
        }
    }

    async fn events(
        &self,
        target: &AgentAddr,
        before_seq: u64,
        turns: u32,
    ) -> Result<Vec<cove_proto::SessionEvent>, AgentError> {
        let session = session_of(target)?;
        match self
            .call(
                &target.host,
                Request::LoadBefore {
                    session,
                    before_seq,
                    turns,
                },
            )
            .await?
        {
            Response::Events { events } => Ok(events),
            r => Err(unexpected(&r)),
        }
    }

    /// The seq of `target`'s last event; 0 when it has none.
    async fn last_seq(&self, target: &AgentAddr) -> Result<u64, AgentError> {
        Ok(self
            .events(target, u64::MAX, 1)
            .await?
            .last()
            .map_or(0, |e| e.seq))
    }

    /// `target`'s events after seq `seen`, read back from its end a few turns at a time.
    async fn since(
        &self,
        target: &AgentAddr,
        seen: u64,
    ) -> Result<Vec<cove_proto::SessionEvent>, AgentError> {
        const TURNS_PER_READ: u32 = 4;
        let mut window = Vec::new();
        let mut before = u64::MAX;
        loop {
            let page = self.events(target, before, TURNS_PER_READ).await?;
            let Some(first) = page.first().map(|e| e.seq) else {
                break;
            };
            // A page reaches back to `seen`, to the log's start, or (a host that ignores `before_seq`) no further
            // than the last one.
            let reached = first <= seen.saturating_add(1) || first <= 1 || first >= before;
            window.splice(
                0..0,
                page.into_iter().filter(|e| e.seq > seen && e.seq < before),
            );
            if reached {
                break;
            }
            before = first;
        }
        Ok(window)
    }

    /// The assistant text of `target`'s last turn.
    pub async fn result(&self, target: &AgentAddr) -> Result<String, AgentError> {
        Ok(render::last_result(
            &self.events(target, u64::MAX, 1).await?,
        ))
    }

    /// `turns` turns before `before_seq` (the newest when `None`) as text.
    pub async fn transcript(
        &self,
        target: &AgentAddr,
        turns: u32,
        before_seq: Option<u64>,
    ) -> Result<Transcript, AgentError> {
        let events = self
            .events(target, before_seq.unwrap_or(u64::MAX), turns)
            .await?;
        Ok(Transcript {
            text: render::transcript(&events),
            before_seq: events.first().map(|e| e.seq),
        })
    }

    pub async fn interrupt(&self, target: &AgentAddr) -> Result<(), AgentError> {
        let session = session_of(target)?;
        self.call(&target.host, Request::Interrupt { session })
            .await
            .map(drop)
    }
}
