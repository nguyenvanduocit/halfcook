//! What agents can do to each other on any cove host: list, send, watch, read.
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

use crate::daemon::Daemon;
use crate::peers::REACH_TIMEOUT;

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
            // A delivery to an idle session answers once Claude has started there.
            let limit = match req {
                Request::Deliver { .. } => REACH_TIMEOUT + crate::deliver::START_WAIT,
                _ => REACH_TIMEOUT,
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
        out.extend(futures_util::future::join_all(probes).await);
        Ok(out)
    }

    pub async fn projects(&self, host: &str) -> Result<Vec<Project>, AgentError> {
        match self.call(host, Request::ListProjects).await? {
            Response::Projects { projects, .. } => Ok(projects),
            r => Err(unexpected(&r)),
        }
    }

    /// Sessions of one project, or of every project when `project` is `None`.
    pub async fn sessions(
        &self,
        host: &str,
        project: Option<ProjectId>,
        include_archived: bool,
    ) -> Result<Vec<SessionInfo>, AgentError> {
        let projects = match project {
            Some(p) => vec![p],
            None => self
                .projects(host)
                .await?
                .into_iter()
                .map(|p| p.id)
                .collect(),
        };
        let mut out = vec![];
        for project in projects {
            match self
                .call(
                    host,
                    Request::ListSessions {
                        project,
                        include_archived,
                    },
                )
                .await?
            {
                Response::Sessions { sessions } => out.extend(sessions),
                r => return Err(unexpected(&r)),
            }
        }
        Ok(out)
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
        self.sessions(&target.host, None, true)
            .await?
            .into_iter()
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
