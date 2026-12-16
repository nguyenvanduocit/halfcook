//! What agents can do to each other on any cove host: query, send, watch, read.
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Weak};
use std::time::Duration;

use cove_net::{Caller, Control, Handler as _, NetError};
use cove_proto::{
    AgentAddr, ControlPush, ErrorCode, PermissionMode, Project, ProjectId, Request, Response,
    SessionId, SessionInfo, SessionStatus,
};
use serde::Serialize;
use tokio::sync::{broadcast, watch};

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

pub mod query;
mod render;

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

/// Status pushes of one host, and for a peer, whether its connection is still up.
struct Watch {
    pushes: broadcast::Receiver<ControlPush>,
    connected: Option<watch::Receiver<Option<Arc<Control>>>>,
}

/// Every agent operation, run as cove requests against this host or a peer host.
#[derive(Clone)]
pub struct Agents {
    daemon: Weak<Daemon>,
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
            match d.dispatch(&Caller::Local, req).await {
                Ok(r) | Err(r) => r,
            }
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

    async fn watch(&self, host: &str) -> Result<Watch, AgentError> {
        let d = self.daemon()?;
        if host == d.self_name().await {
            return Ok(Watch {
                pushes: d.pushes(),
                connected: None,
            });
        }
        let r = d.peers().connection(d.node().await, host).await?;
        Ok(Watch {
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

    pub async fn create_session(
        &self,
        host: &str,
        project: ProjectId,
        title: Option<String>,
        mode: PermissionMode,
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

    /// Queues `text` as a prompt of `to`, signed `from`. Returns once the target host accepted it.
    pub async fn send(
        &self,
        from: &AgentAddr,
        to: &AgentAddr,
        text: &str,
    ) -> Result<(), AgentError> {
        let session = session_of(to)?;
        let req = Request::Deliver {
            session,
            from: from.clone(),
            text: text.to_owned(),
        };
        self.call(&to.host, req).await.map(drop)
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
        let Watch {
            mut pushes,
            mut connected,
        } = self.watch(&target.host).await?;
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
